mod achievements;
mod anilist;
mod backup;
mod bangumi;
mod commands;
mod cover_cache;
mod db;
mod diary_collections;
mod list_import;
mod models;
mod roulette;
mod shikimori;
mod sync;
mod tmdb;
mod tv_tracker;

#[cfg(test)]
mod tests;

use db::Database;
use std::sync::Arc;
use sync::commands::SyncState;
use tauri::Manager;

#[tauri::command]
fn greet(name: &str) -> String {
    format!("Hello, {}! You've been greeted from Rust!", name)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .setup(|app| {
            let app_dir = app.path().app_data_dir().expect("failed to get app data dir");
            std::fs::create_dir_all(&app_dir).expect("failed to create app data dir");
            let db_path = app_dir.join("35mm_club.db");

            let database = Database::new(db_path.to_str().unwrap())
                .expect("failed to open database");

            // Миграции
            {
                let conn = database.conn.lock().expect("failed to lock db");
                db::apply_migrations(&conn).expect("failed to apply migrations");
            }

            // Автоочистка кэша обложек (раз в 30 дней, только неиспользуемые)
            {
                let conn = database.conn.lock().expect("failed to lock db");
                if cover_cache::should_cleanup(&conn) {
                    let _ = cover_cache::cleanup(&conn, &app_dir, false);
                }
            }

            // Инициализация identity (генерация ключа при первом запуске)
            let identity = {
                let conn = database.conn.lock().expect("failed to lock db");
                sync::identity::init_identity(&app_dir, &conn)
                    .expect("failed to init identity")
            };

            let database = Arc::new(database);
            app.manage(database.clone());

            // SyncState + listener
            let sync_state = SyncState::new(0); // порт узнаем после bind
            app.manage(sync_state);

            // Android: захватываем MulticastLock для mDNS
            #[cfg(target_os = "android")]
            {
                if let Err(e) = sync::android_multicast::acquire() {
                    #[cfg(debug_assertions)]
                    eprintln!("[sync] MulticastLock: {}", e);
                    let _ = e;
                }
            }

            // Запускаем listener и mDNS в фоне
            let app_handle = app.handle().clone();
            let db_clone = database.clone();
            let identity_clone = identity.clone();
            let app_dir_clone = app_dir.clone();

            tauri::async_runtime::spawn(async move {
                // 1. Находим свободный порт
                let port = match sync::discovery::find_free_port() {
                    Ok(p) => p,
                    Err(e) => {
                        #[cfg(debug_assertions)]
                        eprintln!("[sync] find_free_port: {}", e);
                        let _ = e;
                        return;
                    }
                };

                // 2. Запускаем TCP listener
                match sync::transport::start_listener(
                    app_handle.clone(),
                    db_clone.clone(),
                    identity_clone.device_id.clone(),
                    port,
                ).await {
                    Ok(actual_port) => {
                        // 3. Регистрируем mDNS
                        match sync::discovery::register_service(
                            &identity_clone.device_id,
                            &identity_clone.device_name,
                            actual_port,
                        ).await {
                            Ok(mdns) => {
                                let state = app_handle.state::<SyncState>();
                                let mut guard = state.mdns.lock().await;
                                *guard = Some(mdns);
                            }
                            Err(e) => {
                                #[cfg(debug_assertions)]
                                eprintln!("[sync] mDNS register: {}", e);
                                let _ = e;
                            }
                        }
                    }
                    Err(e) => {
                        #[cfg(debug_assertions)]
                        eprintln!("[sync] listener start: {}", e);
                        let _ = e;
                    }
                }

                let _ = (&app_handle, &app_dir_clone);
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            greet,
            // Существующие команды
            commands::get_stats,
            commands::get_profile,
            commands::update_profile,
            commands::reset_all_data,
            commands::get_achievements,
            commands::get_library,
            commands::search_local_library,
            commands::add_to_library,
            commands::search_movies,
            commands::get_title_details,
            commands::get_user_title_data,
            commands::update_rating,
            commands::update_title_notes,
            commands::set_avatar,
            commands::refresh_metadata,
            commands::refresh_titles_language,
            commands::ensure_title_language,
            commands::search_anime,
            commands::get_anime_details,
            commands::add_anime_to_library,
            commands::get_anime_progress,
            commands::update_anime_progress,
            commands::export_data,
            commands::import_data,
            // Импорт списков из внешних трекеров
            list_import::import_list_preview,
            list_import::import_list_apply,
            // Кэш обложек
            commands::cache_cover,
            commands::cleanup_cover_cache,
            diary_collections::get_rewatches,
            diary_collections::get_all_rewatches,
            diary_collections::add_rewatch,
            diary_collections::delete_rewatch,
            tv_tracker::get_tv_seasons,
            tv_tracker::get_season_episodes,
            tv_tracker::mark_episode_watched,
            tv_tracker::mark_all_episodes_watched,
            diary_collections::get_diary,
            diary_collections::get_library_diary,
            diary_collections::get_collections,
            diary_collections::create_collection,
            diary_collections::delete_collection,
            diary_collections::get_collection_items,
            diary_collections::add_to_collection,
            diary_collections::remove_from_collection,
            diary_collections::get_user_collections_for_title,
            // Синк
            sync::commands::sync_get_identity,
            sync::commands::sync_rename_device,
            sync::commands::sync_get_status,
            sync::commands::sync_get_peers,
            sync::commands::sync_forget_peer,
            sync::commands::sync_now,
            sync::commands::sync_pair_and_sync,
            sync::commands::sync_respond_pair_request,
            sync::commands::sync_get_pending_pair_requests,
            // Рулетка
            roulette::roll_random,
			roulette::roll_random_batch,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
