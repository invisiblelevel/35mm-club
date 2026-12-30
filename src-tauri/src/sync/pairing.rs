//! Явное согласие на спаривание (pending-pairing gate).
//!
//! Когда неизвестное устройство подключается с `Hello.accept_unknown = true`,
//! сервер НЕ добавляет его в `sync_peers` и НЕ начинает синк. Вместо этого:
//!   1. создаётся запись в in-memory `PendingPairRequests`;
//!   2. в UI отправляется событие `sync:pair_request` с payload
//!      `{ request_id, device_id, device_name }`;
//!   3. сервер ждёт до 60 секунд решения пользователя (oneshot);
//!   4. `sync_respond_pair_request(request_id, accept)` будит ожидание.
//!
//! Только после `accept = true` transport вставляет пира и продолжает handshake.
//! При отказе/таймауте сервер шлёт `Bye` и закрывает соединение.
//!
//! События:
//!   - `sync:pair_request` — payload [`PairRequest`] (см. ниже).
//!   - `sync:pair_request_resolved` — payload `{ request_id, accepted, reason }`,
//!     необязательное уведомление, чтобы UI мог убрать «висящий» запрос
//!     (например, после таймаута). `reason`: "user" | "timeout" | "unavailable".

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use tokio::sync::{oneshot, Mutex};

/// Имя Tauri-события для запроса согласия на спаривание.
pub const PAIR_REQUEST_EVENT: &str = "sync:pair_request";
/// Имя Tauri-события, которым сервер сообщает, что запрос больше не актуален.
pub const PAIR_REQUEST_RESOLVED_EVENT: &str = "sync:pair_request_resolved";

/// Сколько ждём ответа пользователя на запрос спаривания.
pub const PAIR_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Максимум одновременно висящих запросов (защита от флуда с LAN).
pub const MAX_PENDING_PAIR_REQUESTS: usize = 16;

/// Публичное описание запроса (уходит в UI и возвращается из
/// `sync_get_pending_pair_requests`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRequest {
    pub request_id: String,
    pub device_id: String,
    pub device_name: String,
}

/// Необязательное уведомление о закрытии запроса.
#[derive(Debug, Clone, Serialize)]
pub struct PairRequestResolved {
    pub request_id: String,
    pub accepted: bool,
    /// "user" — ответил пользователь, "timeout" — истекло ожидание.
    pub reason: &'static str,
}

struct PendingEntry {
    info: PairRequest,
    responder: oneshot::Sender<bool>,
}

enum Decision {
    Accepted,
    Rejected,
    Timeout,
}

/// In-memory карта ожидающих подтверждения запросов.
/// Хранится в `SyncState` (Arc внутри, дешёво клонируется).
#[derive(Clone, Default)]
pub struct PendingPairRequests {
    inner: Arc<Mutex<HashMap<String, PendingEntry>>>,
}

impl PendingPairRequests {
    pub fn new() -> Self {
        Self::default()
    }

    /// Текущие ожидающие запросы (для `sync_get_pending_pair_requests`).
    pub async fn list(&self) -> Vec<PairRequest> {
        let map = self.inner.lock().await;
        map.values().map(|e| e.info.clone()).collect()
    }

    /// Ответ пользователя на запрос. Возвращает Err, если запрос уже истёк
    /// или был обработан (повторный клик безопасен — просто ошибка).
    pub async fn respond(&self, request_id: &str, accept: bool) -> Result<(), String> {
        let entry = {
            let mut map = self.inner.lock().await;
            map.remove(request_id)
        };
        let entry = entry.ok_or_else(|| "Запрос на спаривание не найден или уже истёк".to_string())?;
        entry
            .responder
            .send(accept)
            .map_err(|_| "Запрос на спаривание уже истёк".to_string())
    }

    /// Регистрирует запрос, шлёт событие в UI и возвращает receiver для ожидания.
    pub async fn register(
        &self,
        app: &AppHandle,
        device_id: String,
        device_name: String,
    ) -> Result<(String, oneshot::Receiver<bool>), String> {
        let request = {
            let mut map = self.inner.lock().await;
            // Один pending-запрос на устройство: не плодим модалки, если пир
            // повторно подключается, пока пользователь ещё не ответил.
            if map.values().any(|e| e.info.device_id == device_id) {
                return Err("Запрос от этого устройства уже ожидает подтверждения".to_string());
            }
            if map.len() >= MAX_PENDING_PAIR_REQUESTS {
                return Err("Слишком много запросов на спаривание".to_string());
            }
            let request_id = new_request_id();
            let (tx, rx) = oneshot::channel();
            let info = PairRequest {
                request_id: request_id.clone(),
                device_id,
                device_name,
            };
            map.insert(
                request_id.clone(),
                PendingEntry {
                    info: info.clone(),
                    responder: tx,
                },
            );
            (info, rx)
        };

        let (info, rx) = request;
        if let Err(e) = app.emit(PAIR_REQUEST_EVENT, &info) {
            // Не оставляем «висящий» запрос, если UI недоступен.
            self.inner.lock().await.remove(&info.request_id);
            return Err(format!("Не удалось отправить запрос на спаривание: {}", e));
        }
        Ok((info.request_id, rx))
    }

    /// Ждёт решения пользователя не дольше PAIR_REQUEST_TIMEOUT.
    /// По таймауту удаляет запрос из карты, чтобы он не занимал слот.
    async fn wait_for_decision(&self, request_id: &str, rx: oneshot::Receiver<bool>) -> Decision {
        match tokio::time::timeout(PAIR_REQUEST_TIMEOUT, rx).await {
            Ok(Ok(true)) => Decision::Accepted,
            Ok(Ok(false)) => Decision::Rejected,
            // Отправитель пропал (запись удалили) — считаем отказом.
            Ok(Err(_)) => Decision::Rejected,
            Err(_) => {
                self.inner.lock().await.remove(request_id);
                Decision::Timeout
            }
        }
    }
}

/// Генерирует случайный request_id (128 бит).
fn new_request_id() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Результат ожидания согласия (для transport).
pub enum PairOutcome {
    Accepted,
    Rejected,
    Timeout,
}

/// Регистрирует запрос и ждёт до 60 секунд. Возвращает исход.
/// При отказе/таймауте транспорт сам шлёт `Bye` и закрывает соединение.
pub async fn request_and_wait(
    pending: &PendingPairRequests,
    app: &AppHandle,
    device_id: String,
    device_name: String,
) -> Result<PairOutcome, String> {
    let (request_id, rx) = pending.register(app, device_id, device_name).await?;
    let decision = pending.wait_for_decision(&request_id, rx).await;
    let (outcome, accepted, reason) = match decision {
        Decision::Accepted => (PairOutcome::Accepted, true, "user"),
        Decision::Rejected => (PairOutcome::Rejected, false, "user"),
        Decision::Timeout => (PairOutcome::Timeout, false, "timeout"),
    };
    if !accepted {
        let _ = app.emit(
            PAIR_REQUEST_RESOLVED_EVENT,
            &PairRequestResolved {
                request_id,
                accepted,
                reason,
            },
        );
    }
    Ok(outcome)
}
