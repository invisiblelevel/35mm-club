use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use ed25519_dalek::{Signature, Signer, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use rand::RngCore;
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Manager};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::time::timeout;

use super::commands::SyncState;
use super::crdt::{self, ApplyOutcome};
use super::identity;
use super::pairing::{self, PairOutcome, PendingPairRequests};
use super::types::{
    SyncError, SyncMessage, SyncRecord, BATCH_SIZE, CONNECT_TIMEOUT_SECS, MAX_BATCHES_PER_SYNC,
    MAX_BATCH_BYTES, MAX_INCOMING_CONNECTIONS, MAX_MESSAGE_BYTES, MAX_RECORDS_PER_BATCH,
    MAX_RECORD_PAYLOAD_BYTES, MAX_SEQ, PROTOCOL_VERSION, READ_TIMEOUT_SECS, WRITE_TIMEOUT_SECS,
};
use crate::db::Database;

// ============================================================
// JSON-lines: ограниченное чтение/запись + таймауты
// ============================================================

async fn send_msg<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    msg: &SyncMessage,
) -> Result<(), SyncError> {
    let mut json = serde_json::to_string(msg).map_err(|e| SyncError::Internal(e.to_string()))?;
    if json.len() > MAX_MESSAGE_BYTES {
        return Err(SyncError::MessageTooLarge {
            limit: MAX_MESSAGE_BYTES,
        });
    }
    json.push('\n');
    let write = async {
        writer.write_all(json.as_bytes()).await?;
        writer.flush().await?;
        Ok::<(), std::io::Error>(())
    };
    timeout(Duration::from_secs(WRITE_TIMEOUT_SECS), write)
        .await
        .map_err(|_| SyncError::Timeout("запись сообщения".to_string()))?
        .map_err(SyncError::from)
}

async fn recv_msg<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<SyncMessage, SyncError> {
    recv_msg_with_timeout(reader, Duration::from_secs(READ_TIMEOUT_SECS)).await
}

async fn recv_msg_with_timeout<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    wait: Duration,
) -> Result<SyncMessage, SyncError> {
    timeout(wait, recv_msg_inner(reader))
        .await
        .map_err(|_| SyncError::Timeout("чтение сообщения".to_string()))?
}

/// Читает одну JSON-строку, не позволяя пиру прислать больше MAX_MESSAGE_BYTES
/// без перевода строки (read_line без лимита — OOM от одного LAN-узла).
async fn recv_msg_inner<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<SyncMessage, SyncError> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Err(SyncError::Io("connection closed".to_string()));
            }
            break;
        }
        match available.iter().position(|&b| b == b'\n') {
            Some(pos) => {
                if buf.len() + pos > MAX_MESSAGE_BYTES {
                    return Err(SyncError::MessageTooLarge {
                        limit: MAX_MESSAGE_BYTES,
                    });
                }
                buf.extend_from_slice(&available[..pos]);
                reader.consume(pos + 1);
                break;
            }
            None => {
                let len = available.len();
                if buf.len() + len > MAX_MESSAGE_BYTES {
                    return Err(SyncError::MessageTooLarge {
                        limit: MAX_MESSAGE_BYTES,
                    });
                }
                buf.extend_from_slice(available);
                reader.consume(len);
            }
        }
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    serde_json::from_slice(&buf).map_err(|e| SyncError::Internal(format!("parse: {}", e)))
}

async fn send_bye<W: AsyncWriteExt + Unpin>(writer: &mut W, success: bool, message: &str) {
    let _ = send_msg(
        writer,
        &SyncMessage::Bye {
            success,
            message: Some(message.to_string()),
        },
    )
    .await;
}

fn bye_error(message: Option<String>) -> SyncError {
    let msg = message.unwrap_or_else(|| "peer closed the connection".to_string());
    if msg == "pairing_required" {
        SyncError::UnknownPeer
    } else if msg.starts_with("pairing_") {
        SyncError::Pairing(msg)
    } else {
        SyncError::Io(msg)
    }
}

// ============================================================
// Криптография: подписи с доменами и привязкой к сессии
// ============================================================

fn make_nonce() -> (String, [u8; 32]) {
    let mut nonce = [0u8; 32];
    OsRng.fill_bytes(&mut nonce);
    (B64.encode(nonce), nonce)
}

fn decode_verifying_key(pubkey_b64: &str) -> Result<VerifyingKey, SyncError> {
    let pk_bytes = B64.decode(pubkey_b64).map_err(|_| SyncError::BadSignature)?;
    let pk_arr: [u8; 32] = pk_bytes.try_into().map_err(|_| SyncError::BadSignature)?;
    VerifyingKey::from_bytes(&pk_arr).map_err(|_| SyncError::BadSignature)
}

fn decode_signature(sig_b64: &str) -> Result<Signature, SyncError> {
    let sig_bytes = B64.decode(sig_b64).map_err(|_| SyncError::BadSignature)?;
    let sig_arr: [u8; 64] = sig_bytes.try_into().map_err(|_| SyncError::BadSignature)?;
    Ok(Signature::from_bytes(&sig_arr))
}

fn push_len_prefixed(buf: &mut Vec<u8>, data: &[u8]) {
    buf.extend_from_slice(&(data.len() as u32).to_be_bytes());
    buf.extend_from_slice(data);
}

/// Канонический вход подписи: домен + поля с length-prefix (без склеек).
fn auth_payload(domain: &str, fields: &[&str]) -> Vec<u8> {
    let mut buf = Vec::new();
    push_len_prefixed(&mut buf, b"35mmclub-sync-v2");
    push_len_prefixed(&mut buf, domain.as_bytes());
    for f in fields {
        push_len_prefixed(&mut buf, f.as_bytes());
    }
    buf
}

fn sign_fields(domain: &str, fields: &[&str]) -> Result<String, SyncError> {
    let key = identity::signing_key().map_err(SyncError::Internal)?;
    let sig = key.sign(&auth_payload(domain, fields));
    Ok(B64.encode(sig.to_bytes()))
}

fn verify_fields(
    pubkey_b64: &str,
    domain: &str,
    fields: &[&str],
    signature_b64: &str,
) -> Result<(), SyncError> {
    let vk = decode_verifying_key(pubkey_b64)?;
    let sig = decode_signature(signature_b64)?;
    vk.verify(&auth_payload(domain, fields), &sig)
        .map_err(|_| SyncError::BadSignature)
}

/// session_id = SHA-256("session", client_id, server_id, client_nonce, server_nonce).
/// Роли фиксированы: client — инициатор TCP, server — слушатель.
fn compute_session_id(
    client_device_id: &str,
    server_device_id: &str,
    client_nonce_b64: &str,
    server_nonce_b64: &str,
) -> String {
    let payload = auth_payload(
        "session",
        &[
            client_device_id,
            server_device_id,
            client_nonce_b64,
            server_nonce_b64,
        ],
    );
    hex::encode(Sha256::digest(&payload))
}

/// SHA-256 канонического представления записей батча (для подписи Batch).
fn records_digest(records: &[SyncRecord]) -> String {
    fn push(buf: &mut Vec<u8>, data: &[u8]) {
        buf.extend_from_slice(&(data.len() as u64).to_be_bytes());
        buf.extend_from_slice(data);
    }
    let mut buf = Vec::new();
    buf.extend_from_slice(b"35mmclub-sync-v2:records");
    push(&mut buf, &(records.len() as u64).to_be_bytes());
    for r in records {
        push(&mut buf, &r.seq.to_be_bytes());
        push(&mut buf, r.device_id.as_bytes());
        push(&mut buf, r.entity_type.as_bytes());
        push(&mut buf, r.entity_key.as_bytes());
        push(&mut buf, r.action.as_bytes());
        match &r.payload {
            Some(p) => {
                buf.push(1);
                push(&mut buf, p.as_bytes());
            }
            None => buf.push(0),
        }
        push(&mut buf, r.updated_at.as_bytes());
    }
    hex::encode(Sha256::digest(&buf))
}

// ============================================================
// Валидация входящих данных
// ============================================================

fn sanitize_device_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return "Unknown device".to_string();
    }
    trimmed.chars().take(64).collect()
}

fn validate_seq_value(seq: i64, what: &str) -> Result<(), SyncError> {
    if !(0..=MAX_SEQ).contains(&seq) {
        return Err(SyncError::Internal(format!(
            "{} вне допустимого диапазона: {}",
            what, seq
        )));
    }
    Ok(())
}

fn validate_record(rec: &SyncRecord) -> Result<(), SyncError> {
    if rec.seq <= 0 || rec.seq > MAX_SEQ {
        return Err(SyncError::Internal(format!(
            "некорректный seq записи: {}",
            rec.seq
        )));
    }
    if rec.action != "upsert" && rec.action != "delete" {
        return Err(SyncError::Internal(format!(
            "некорректный action записи: {}",
            rec.action
        )));
    }
    if rec.device_id.is_empty() || rec.device_id.len() > 128 {
        return Err(SyncError::Internal("некорректный device_id записи".into()));
    }
    if rec.entity_type.is_empty() || rec.entity_type.len() > 64 {
        return Err(SyncError::Internal("некорректный entity_type записи".into()));
    }
    if rec.entity_key.is_empty() || rec.entity_key.len() > 2048 {
        return Err(SyncError::Internal("некорректный entity_key записи".into()));
    }
    if rec.updated_at.is_empty() || rec.updated_at.len() > 64 {
        return Err(SyncError::Internal("некорректный updated_at записи".into()));
    }
    if let Some(p) = &rec.payload {
        if p.len() > MAX_RECORD_PAYLOAD_BYTES {
            return Err(SyncError::Internal(format!(
                "payload записи больше {} байт",
                MAX_RECORD_PAYLOAD_BYTES
            )));
        }
    }
    Ok(())
}

fn validate_batch(records: &[SyncRecord], last: bool) -> Result<(), SyncError> {
    if records.len() > MAX_RECORDS_PER_BATCH {
        return Err(SyncError::Internal(format!(
            "слишком много записей в батче: {}",
            records.len()
        )));
    }
    if records.is_empty() && !last {
        return Err(SyncError::Internal(
            "пустой батч должен быть последним".to_string(),
        ));
    }
    let mut prev = 0i64;
    for rec in records {
        validate_record(rec)?;
        if rec.seq <= prev {
            return Err(SyncError::Internal(
                "записи батча должны идти строго по возрастанию seq".to_string(),
            ));
        }
        prev = rec.seq;
    }
    Ok(())
}

// ============================================================
// Чтение sync_log / применение батча
// ============================================================

fn collect_records_after(
    conn: &rusqlite::Connection,
    after_seq: i64,
    limit: usize,
) -> Result<Vec<SyncRecord>, SyncError> {
    let mut stmt = conn
        .prepare(
            "SELECT seq, device_id, entity_type, entity_key, action, payload, updated_at
             FROM sync_log WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
        )
        .map_err(|e| SyncError::Internal(e.to_string()))?;

    let rows = stmt
        .query_map(rusqlite::params![after_seq, limit as i64], |r| {
            Ok(SyncRecord {
                seq: r.get(0)?,
                device_id: r.get(1)?,
                entity_type: r.get(2)?,
                entity_key: r.get(3)?,
                action: r.get(4)?,
                payload: r.get(5)?,
                updated_at: r.get(6)?,
            })
        })
        .map_err(|e| SyncError::Internal(e.to_string()))?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| SyncError::Internal(e.to_string()))?);
    }
    Ok(out)
}

/// Собирает очередной батч: не больше BATCH_SIZE записей и ~MAX_BATCH_BYTES
/// payload'ов. Возвращает (records, last), где last честно означает «после
/// этого батча в sync_log больше нет записей» (в т.ч. при обрезке по размеру).
fn collect_batch(
    conn: &rusqlite::Connection,
    after_seq: i64,
) -> Result<(Vec<SyncRecord>, bool), SyncError> {
    let mut records = collect_records_after(
        conn,
        after_seq,
        BATCH_SIZE.min(MAX_RECORDS_PER_BATCH),
    )?;

    let mut approx = 0usize;
    let mut keep = records.len();
    for (i, r) in records.iter().enumerate() {
        let size = r.payload.as_ref().map(|p| p.len()).unwrap_or(0)
            + r.device_id.len()
            + r.entity_type.len()
            + r.entity_key.len()
            + r.updated_at.len()
            + 128;
        if i > 0 && approx + size > MAX_BATCH_BYTES {
            keep = i;
            break;
        }
        approx += size;
    }
    records.truncate(keep);

    let last_seq = records.last().map(|r| r.seq).unwrap_or(after_seq);
    let has_more: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_log WHERE seq > ?1)",
            [last_seq],
            |r| r.get(0),
        )
        .map_err(|e| SyncError::Internal(e.to_string()))?;
    Ok((records, has_more == 0))
}

/// Применяет входящий батч и возвращает (новый contiguous-курсор, сколько
/// записей реально применено).
///
/// Курсор — последний seq НЕПРЕРЫВНО обработанного префикса. Если запись
/// вернула ApplyOutcome::Deferred (нет зависимости), курсор останавливается
/// перед ней; последующие записи батча всё равно применяются (зависимость
/// может прийти в этом же/следующем батче), но ACK не перепрыгнет дыру.
/// Отправитель увидит ack < отправленного и повторит хвост в следующей сессии.
fn apply_incoming_batch(
    conn: &mut rusqlite::Connection,
    local_device_id: &str,
    remote_id: &str,
    base_cursor: i64,
    records: &[SyncRecord],
) -> Result<(i64, usize), SyncError> {
    let tx = conn
        .transaction()
        .map_err(|e| SyncError::Internal(e.to_string()))?;
    let mut cursor = base_cursor;
    let mut blocked = false;
    let mut applied_count = 0usize;

    for rec in records {
        if rec.seq <= cursor {
            // Уже было обработано в этой/предыдущей сессии — идемпотентно пропускаем.
            continue;
        }
        let outcome = if rec.device_id == local_device_id {
            ApplyOutcome::Skipped
        } else {
            crdt::apply_remote_change_outcome(&tx, rec).map_err(|e| {
                SyncError::Internal(format!("apply seq {} ({}): {}", rec.seq, rec.entity_type, e))
            })?
        };

        match outcome {
            ApplyOutcome::Applied => {
                applied_count += 1;
                if !blocked {
                    cursor = rec.seq;
                }
            }
            ApplyOutcome::Skipped => {
                if !blocked {
                    cursor = rec.seq;
                }
            }
            ApplyOutcome::Deferred => {
                blocked = true;
            }
        }
    }

    // last_pulled_seq не откатываем назад (защита от параллельной сессии).
    tx.execute(
        "UPDATE sync_peers
         SET last_pulled_seq = CASE WHEN last_pulled_seq < ?1 THEN ?1 ELSE last_pulled_seq END,
             last_seen_at = datetime('now')
         WHERE device_id = ?2",
        rusqlite::params![cursor, remote_id],
    )
    .map_err(|e| SyncError::Internal(e.to_string()))?;
    tx.commit()
        .map_err(|e| SyncError::Internal(e.to_string()))?;

    Ok((cursor, applied_count))
}

// ============================================================
// Сервер
// ============================================================

/// Запускает TCP-listener.
///
/// ВНИМАНИЕ: сигнатура изменена — первым параметром добавлен `AppHandle`,
/// чтобы emit'ить `sync:pair_request` в UI при подключении неизвестного пира.
pub async fn start_listener(
    app: AppHandle,
    db: Arc<Database>,
    local_device_id: String,
    requested_port: u16,
) -> Result<u16, SyncError> {
    let listener = TcpListener::bind(("0.0.0.0", requested_port))
        .await
        .map_err(|e| SyncError::Io(format!("bind {}: {}", requested_port, e)))?;

    let actual_port = listener
        .local_addr()
        .map_err(|e| SyncError::Io(e.to_string()))?
        .port();

    // In-memory карта ожидающих подтверждения спаривания живёт в SyncState.
    let pending: PendingPairRequests = {
        let state = app.state::<SyncState>();
        state.pending_pair_requests.clone()
    };

    tokio::spawn(async move {
        let semaphore = Arc::new(Semaphore::new(MAX_INCOMING_CONNECTIONS));
        loop {
            match listener.accept().await {
                Ok((stream, addr)) => {
                    // Ограничиваем число одновременных обработчиков: лишние
                    // соединения сразу закрываем (не spawned-задачи).
                    let permit = match semaphore.clone().try_acquire_owned() {
                        Ok(p) => p,
                        Err(_) => {
                            eprintln!("[sync] too many incoming connections, drop {}", addr);
                            drop(stream);
                            continue;
                        }
                    };
                    let app = app.clone();
                    let pending = pending.clone();
                    let db = db.clone();
                    let local_id = local_device_id.clone();
                    tokio::spawn(async move {
                        let _permit = permit; // держим слот до конца обработки
                        if let Err(e) = handle_incoming(app, pending, stream, db, local_id).await {
                            eprintln!("[sync] incoming from {} error: {}", addr, e);
                        }
                    });
                }
                Err(e) => eprintln!("[sync] accept error: {}", e),
            }
        }
    });

    Ok(actual_port)
}

async fn handle_incoming(
    app: AppHandle,
    pending: PendingPairRequests,
    stream: TcpStream,
    db: Arc<Database>,
    local_device_id: String,
) -> Result<(), SyncError> {
    let _ = stream.set_nodelay(true);
    let (reader, writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut writer = writer;

    // 1. HELLO
    let (remote_id, remote_name, remote_pubkey, client_nonce_b64, accept_unknown) =
        match recv_msg(&mut reader).await? {
            SyncMessage::Hello {
                protocol_version,
                device_id,
                device_name,
                public_key,
                nonce,
                signature,
                accept_unknown,
            } => {
                if protocol_version != PROTOCOL_VERSION {
                    send_bye(
                        &mut writer,
                        false,
                        &format!(
                            "protocol mismatch: remote={} local={}",
                            protocol_version, PROTOCOL_VERSION
                        ),
                    )
                    .await;
                    return Err(SyncError::ProtocolMismatch {
                        remote: protocol_version,
                        local: PROTOCOL_VERSION,
                    });
                }
                if device_id == local_device_id {
                    send_bye(&mut writer, false, "self").await;
                    return Err(SyncError::Internal("сам с собой".to_string()));
                }

                let version = protocol_version.to_string();
                verify_fields(&public_key, "hello", &[&version, &device_id, &nonce], &signature)?;
                // device_id должен быть производным от pubkey (нельзя назваться
                // чужим id, подсунув собственный ключ).
                let derived = identity::device_id_from_public_key(&public_key)
                    .map_err(|_| SyncError::BadSignature)?;
                if derived != device_id {
                    return Err(SyncError::BadSignature);
                }
                let nonce_bytes = B64.decode(&nonce).map_err(|_| SyncError::BadSignature)?;
                if nonce_bytes.len() != 32 {
                    return Err(SyncError::BadSignature);
                }

                (
                    device_id,
                    sanitize_device_name(&device_name),
                    public_key,
                    nonce,
                    accept_unknown,
                )
            }
            _ => return Err(SyncError::Internal("ожидался HELLO".to_string())),
        };

    // 2. Проверяем, что пир спарен и его ключ не подменён
    let mut known_peer = {
        let conn = db
            .conn
            .lock()
            .map_err(|e| SyncError::Internal(e.to_string()))?;
        let stored: Option<String> = conn
            .query_row(
                "SELECT public_key FROM sync_peers WHERE device_id = ?1",
                [&remote_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| SyncError::Internal(e.to_string()))?;
        match stored {
            Some(pk) if pk == remote_pubkey => true,
            Some(_) => return Err(SyncError::BadSignature),
            None => false,
        }
    };

    // 3. PENDING-PAIRING GATE.
    // Неизвестный пир НЕ добавляется автоматически. Даже если он прислал
    // accept_unknown=true (пользователь на его стороне нажал «Подключить»),
    // нужно ЯВНОЕ согласие пользователя НА ЭТОМ устройстве.
    if !known_peer {
        if !accept_unknown {
            send_bye(&mut writer, false, "pairing_required").await;
            return Err(SyncError::UnknownPeer);
        }

        match pairing::request_and_wait(&pending, &app, remote_id.clone(), remote_name.clone())
            .await
        {
            Ok(PairOutcome::Accepted) => {
                // Согласие получено — только теперь вставляем пира.
                let stored = {
                    let conn = db
                        .conn
                        .lock()
                        .map_err(|e| SyncError::Internal(e.to_string()))?;
                    conn.execute(
                        "INSERT OR IGNORE INTO sync_peers (device_id, device_name, public_key)
                         VALUES (?1, ?2, ?3)",
                        rusqlite::params![&remote_id, &remote_name, &remote_pubkey],
                    )
                    .map_err(|e| SyncError::Internal(e.to_string()))?;
                    // Перечитываем: параллельный запрос мог уже вставить/занять id.
                    conn.query_row(
                        "SELECT public_key FROM sync_peers WHERE device_id = ?1",
                        [&remote_id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(|e| SyncError::Internal(e.to_string()))?
                };
                match stored {
                    Some(pk) if pk == remote_pubkey => known_peer = true,
                    _ => {
                        send_bye(&mut writer, false, "pairing_conflict").await;
                        return Err(SyncError::BadSignature);
                    }
                }
            }
            Ok(PairOutcome::Rejected) => {
                send_bye(&mut writer, false, "pairing_rejected").await;
                return Err(SyncError::Pairing(
                    "пользователь отклонил запрос на спаривание".to_string(),
                ));
            }
            Ok(PairOutcome::Timeout) => {
                send_bye(&mut writer, false, "pairing_timeout").await;
                return Err(SyncError::Pairing(
                    "истекло время ожидания подтверждения спаривания".to_string(),
                ));
            }
            Err(e) => {
                send_bye(&mut writer, false, "pairing_unavailable").await;
                return Err(SyncError::Pairing(e));
            }
        }
    }

    // 4. HELLO_ACK (подпись сервера: домен + его nonce + id/ nonce клиента)
    let local_identity = {
        let conn = db
            .conn
            .lock()
            .map_err(|e| SyncError::Internal(e.to_string()))?;
        identity::current_identity(&conn).map_err(SyncError::Internal)?
    };
    let (ack_nonce, _ack_nonce_bytes) = make_nonce();
    let version = PROTOCOL_VERSION.to_string();
    let ack_sig = sign_fields(
        "hello_ack",
        &[
            &version,
            &local_identity.device_id,
            &ack_nonce,
            &remote_id,
            &client_nonce_b64,
        ],
    )?;

    send_msg(
        &mut writer,
        &SyncMessage::HelloAck {
            protocol_version: PROTOCOL_VERSION,
            device_id: local_identity.device_id.clone(),
            device_name: local_identity.device_name.clone(),
            public_key: local_identity.public_key.clone(),
            nonce: ack_nonce.clone(),
            signature: ack_sig,
            known_peer,
        },
    )
    .await?;

    let session_id = compute_session_id(
        &remote_id,
        &local_identity.device_id,
        &client_nonce_b64,
        &ack_nonce,
    );

    // 5. READY: клиент обязан подписать session_id своим ключом (proof-of-possession).
    let client_last_pulled = match recv_msg(&mut reader).await? {
        SyncMessage::Ready {
            last_pulled_seq,
            session_id: ready_sid,
            signature,
        } => {
            if ready_sid != session_id {
                send_bye(&mut writer, false, "auth_failed").await;
                return Err(SyncError::BadSignature);
            }
            validate_seq_value(last_pulled_seq, "last_pulled_seq")?;
            verify_fields(
                &remote_pubkey,
                "ready",
                &[&session_id, &last_pulled_seq.to_string()],
                &signature,
            )?;
            last_pulled_seq
        }
        SyncMessage::Bye { message, .. } => return Err(bye_error(message)),
        _ => return Err(SyncError::Internal("ожидался READY".to_string())),
    };

    let our_last_pulled_raw: i64 = {
        let conn = db
            .conn
            .lock()
            .map_err(|e| SyncError::Internal(e.to_string()))?;
        conn.query_row(
            "SELECT last_pulled_seq FROM sync_peers WHERE device_id = ?1",
            [&remote_id],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map_err(|e| SyncError::Internal(e.to_string()))?
        .unwrap_or(0)
    };
    let our_last_pulled = our_last_pulled_raw.clamp(0, MAX_SEQ);

    let ready_ack_sig = sign_fields(
        "ready_ack",
        &[&session_id, &our_last_pulled.to_string()],
    )?;
    send_msg(
        &mut writer,
        &SyncMessage::ReadyAck {
            last_pulled_seq: our_last_pulled,
            session_id: session_id.clone(),
            signature: ready_ack_sig,
        },
    )
    .await?;

    // 6. PUSH: свои записи клиенту (сервер → клиент).
    let mut send_cursor = client_last_pulled;
    let mut acked_cursor = client_last_pulled;
    let mut push_batch_seq: u64 = 0;
    loop {
        let (records, last) = {
            let conn = db
                .conn
                .lock()
                .map_err(|e| SyncError::Internal(e.to_string()))?;
            collect_batch(&conn, send_cursor)?
        };
        let max_sent = records.last().map(|r| r.seq).unwrap_or(send_cursor);
        let digest = records_digest(&records);
        let sig = sign_fields(
            "batch",
            &[
                &session_id,
                &push_batch_seq.to_string(),
                if last { "1" } else { "0" },
                &digest,
            ],
        )?;
        send_msg(
            &mut writer,
            &SyncMessage::Batch {
                records,
                last,
                batch_seq: push_batch_seq,
                session_id: session_id.clone(),
                signature: sig,
            },
        )
        .await?;

        match recv_msg(&mut reader).await? {
            SyncMessage::BatchAck {
                applied_seq,
                batch_seq,
                session_id: ack_sid,
                signature: ack_sig,
            } => {
                if ack_sid != session_id || batch_seq != push_batch_seq {
                    return Err(SyncError::BadSignature);
                }
                verify_fields(
                    &remote_pubkey,
                    "batch_ack",
                    &[
                        &session_id,
                        &batch_seq.to_string(),
                        &applied_seq.to_string(),
                    ],
                    &ack_sig,
                )?;
                // ACK не может откатываться назад и не может превышать
                // максимальный seq, который мы реально отправили.
                let max_allowed = max_sent.max(client_last_pulled);
                if applied_seq < acked_cursor || applied_seq > max_allowed {
                    return Err(SyncError::Internal(format!(
                        "некорректный applied_seq {} (допустимо {}..={})",
                        applied_seq, acked_cursor, max_allowed
                    )));
                }
                acked_cursor = applied_seq;
            }
            SyncMessage::Bye { message, .. } => return Err(bye_error(message)),
            _ => return Err(SyncError::Internal("ожидался BatchAck".to_string())),
        }

        if last {
            break;
        }
        send_cursor = max_sent;
        push_batch_seq += 1;
        if push_batch_seq > MAX_BATCHES_PER_SYNC {
            return Err(SyncError::Internal(
                "слишком много батчей за одну сессию".to_string(),
            ));
        }
    }

    // 7. PULL: получаем от клиента.
    let mut recv_cursor = our_last_pulled;
    let mut pull_batch_seq: u64 = 0;
    loop {
        match recv_msg(&mut reader).await? {
            SyncMessage::Batch {
                records,
                last,
                batch_seq,
                session_id: batch_sid,
                signature,
            } => {
                if batch_sid != session_id || batch_seq != pull_batch_seq {
                    return Err(SyncError::BadSignature);
                }
                validate_batch(&records, last)?;
                let digest = records_digest(&records);
                verify_fields(
                    &remote_pubkey,
                    "batch",
                    &[
                        &session_id,
                        &batch_seq.to_string(),
                        if last { "1" } else { "0" },
                        &digest,
                    ],
                    &signature,
                )?;

                let (new_cursor, _applied) = {
                    let mut conn = db
                        .conn
                        .lock()
                        .map_err(|e| SyncError::Internal(e.to_string()))?;
                    apply_incoming_batch(
                        &mut conn,
                        &local_identity.device_id,
                        &remote_id,
                        recv_cursor,
                        &records,
                    )?
                };
                recv_cursor = new_cursor;

                let ack_sig = sign_fields(
                    "batch_ack",
                    &[
                        &session_id,
                        &batch_seq.to_string(),
                        &recv_cursor.to_string(),
                    ],
                )?;
                send_msg(
                    &mut writer,
                    &SyncMessage::BatchAck {
                        applied_seq: recv_cursor,
                        batch_seq,
                        session_id: session_id.clone(),
                        signature: ack_sig,
                    },
                )
                .await?;

                pull_batch_seq += 1;
                if last {
                    break;
                }
                if pull_batch_seq > MAX_BATCHES_PER_SYNC {
                    return Err(SyncError::Internal(
                        "слишком много батчей за одну сессию".to_string(),
                    ));
                }
            }
            SyncMessage::Bye { message, .. } => return Err(bye_error(message)),
            _ => return Err(SyncError::Internal("ожидался Batch".to_string())),
        }
    }

    // 8. last_pushed_seq = только подтверждённый клиентом contiguous-курсор.
    //    Если что-то осталось Deferred, здесь будет меньше отправленного —
    //    следующий синк повторит хвост.
    {
        let conn = db
            .conn
            .lock()
            .map_err(|e| SyncError::Internal(e.to_string()))?;
        conn.execute(
            "UPDATE sync_peers
             SET last_pushed_seq = CASE WHEN last_pushed_seq > ?1 THEN last_pushed_seq ELSE ?1 END,
                 last_seen_at = datetime('now')
             WHERE device_id = ?2",
            rusqlite::params![acked_cursor, &remote_id],
        )
        .map_err(|e| SyncError::Internal(e.to_string()))?;
    }

    send_msg(
        &mut writer,
        &SyncMessage::Bye {
            success: true,
            message: None,
        },
    )
    .await?;

    Ok(())
}

// ============================================================
// Клиент
// ============================================================

pub struct ClientSyncResult {
    pub pushed: usize,
    pub pulled: usize,
    pub known_peer: bool,
    pub peer_name: String,
}

pub async fn sync_with_peer(
    db: Arc<Database>,
    address: &str,
    expected_peer_id: Option<&str>,
    force_pair: bool,
) -> Result<ClientSyncResult, SyncError> {
    let stream = timeout(
        Duration::from_secs(CONNECT_TIMEOUT_SECS),
        TcpStream::connect(address),
    )
    .await
    .map_err(|_| SyncError::Timeout(format!("подключение к {}", address)))?
    .map_err(|e| SyncError::Io(format!("connect {}: {}", address, e)))?;
    let _ = stream.set_nodelay(true);
    let (reader, writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut writer = writer;

    let local_identity = {
        let conn = db
            .conn
            .lock()
            .map_err(|e| SyncError::Internal(e.to_string()))?;
        identity::current_identity(&conn).map_err(SyncError::Internal)?
    };

    // 1. HELLO
    let (client_nonce, _client_nonce_bytes) = make_nonce();
    let version = PROTOCOL_VERSION.to_string();
    let hello_sig = sign_fields(
        "hello",
        &[&version, &local_identity.device_id, &client_nonce],
    )?;
    send_msg(
        &mut writer,
        &SyncMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            device_id: local_identity.device_id.clone(),
            device_name: local_identity.device_name.clone(),
            public_key: local_identity.public_key.clone(),
            nonce: client_nonce.clone(),
            signature: hello_sig,
            accept_unknown: force_pair,
        },
    )
    .await?;

    // 2. HELLO_ACK. Если мы просим спаривание, на той стороне пользователь
    //    может думать до 60 секунд — ждём дольше обычного таймаута.
    let ack_wait = if force_pair {
        Duration::from_secs(pairing::PAIR_REQUEST_TIMEOUT.as_secs() + READ_TIMEOUT_SECS + 10)
    } else {
        Duration::from_secs(READ_TIMEOUT_SECS)
    };
    let (remote_id, remote_name, remote_pubkey, remote_nonce_b64, known_peer) =
        match recv_msg_with_timeout(&mut reader, ack_wait).await? {
            SyncMessage::HelloAck {
                protocol_version,
                device_id,
                device_name,
                public_key,
                nonce,
                signature,
                known_peer,
            } => {
                if protocol_version != PROTOCOL_VERSION {
                    return Err(SyncError::ProtocolMismatch {
                        remote: protocol_version,
                        local: PROTOCOL_VERSION,
                    });
                }
                if let Some(expected) = expected_peer_id {
                    if expected != device_id {
                        return Err(SyncError::Internal(format!(
                            "ожидали пира {}, получили {}",
                            expected, device_id
                        )));
                    }
                }
                let version = protocol_version.to_string();
                verify_fields(
                    &public_key,
                    "hello_ack",
                    &[
                        &version,
                        &device_id,
                        &nonce,
                        &local_identity.device_id,
                        &client_nonce,
                    ],
                    &signature,
                )?;
                let derived = identity::device_id_from_public_key(&public_key)
                    .map_err(|_| SyncError::BadSignature)?;
                if derived != device_id {
                    return Err(SyncError::BadSignature);
                }
                let nonce_bytes = B64.decode(&nonce).map_err(|_| SyncError::BadSignature)?;
                if nonce_bytes.len() != 32 {
                    return Err(SyncError::BadSignature);
                }
                (
                    device_id,
                    sanitize_device_name(&device_name),
                    public_key,
                    nonce,
                    known_peer,
                )
            }
            SyncMessage::Bye { message, .. } => return Err(bye_error(message)),
            _ => return Err(SyncError::Internal("ожидался HELLO_ACK".to_string())),
        };

    // 3. Проверяем pubkey против локально сохранённого
    let stored_pubkey: Option<String> = {
        let conn = db
            .conn
            .lock()
            .map_err(|e| SyncError::Internal(e.to_string()))?;
        conn.query_row(
            "SELECT public_key FROM sync_peers WHERE device_id = ?1",
            [&remote_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| SyncError::Internal(e.to_string()))?
    };

    if let Some(stored) = &stored_pubkey {
        if stored != &remote_pubkey {
            return Err(SyncError::BadSignature);
        }
    }

    if stored_pubkey.is_none() && !force_pair {
        // Локально пир не спарен, а пользователь не нажимал «Подключить».
        send_bye(&mut writer, false, "pairing_required").await;
        return Err(SyncError::UnknownPeer);
    }

    // 4. Если force_pair и локально пира ещё нет — добавляем ТОЛЬКО ПОСЛЕ
    //    HelloAck, т.е. когда пользователь на той стороне уже согласился.
    if stored_pubkey.is_none() {
        let stored = {
            let conn = db
                .conn
                .lock()
                .map_err(|e| SyncError::Internal(e.to_string()))?;
            conn.execute(
                "INSERT OR IGNORE INTO sync_peers (device_id, device_name, public_key)
                 VALUES (?1, ?2, ?3)",
                rusqlite::params![&remote_id, &remote_name, &remote_pubkey],
            )
            .map_err(|e| SyncError::Internal(e.to_string()))?;
            conn.query_row(
                "SELECT public_key FROM sync_peers WHERE device_id = ?1",
                [&remote_id],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| SyncError::Internal(e.to_string()))?
        };
        match stored {
            Some(pk) if pk == remote_pubkey => {}
            _ => return Err(SyncError::BadSignature),
        }
    }

    let session_id = compute_session_id(
        &local_identity.device_id,
        &remote_id,
        &client_nonce,
        &remote_nonce_b64,
    );

    // 5. READY (подписан ключом клиента поверх session_id => proof-of-possession)
    let our_last_pulled: i64 = {
        let conn = db
            .conn
            .lock()
            .map_err(|e| SyncError::Internal(e.to_string()))?;
        conn.query_row(
            "SELECT last_pulled_seq FROM sync_peers WHERE device_id = ?1",
            [&remote_id],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map_err(|e| SyncError::Internal(e.to_string()))?
        .unwrap_or(0)
    }
    .clamp(0, MAX_SEQ);

    let ready_sig = sign_fields("ready", &[&session_id, &our_last_pulled.to_string()])?;
    send_msg(
        &mut writer,
        &SyncMessage::Ready {
            last_pulled_seq: our_last_pulled,
            session_id: session_id.clone(),
            signature: ready_sig,
        },
    )
    .await?;

    // 6. READY_ACK (сервер тоже подтверждает владение ключом)
    let remote_last_pulled = match recv_msg(&mut reader).await? {
        SyncMessage::ReadyAck {
            last_pulled_seq,
            session_id: ready_sid,
            signature,
        } => {
            if ready_sid != session_id {
                return Err(SyncError::BadSignature);
            }
            validate_seq_value(last_pulled_seq, "remote last_pulled_seq")?;
            verify_fields(
                &remote_pubkey,
                "ready_ack",
                &[&session_id, &last_pulled_seq.to_string()],
                &signature,
            )?;
            last_pulled_seq
        }
        SyncMessage::Bye { message, .. } => return Err(bye_error(message)),
        _ => return Err(SyncError::Internal("ожидался READY_ACK".to_string())),
    };

    // 7. PULL: получаем от сервера
    let mut pulled_count = 0usize;
    let mut recv_cursor = our_last_pulled;
    let mut pull_batch_seq: u64 = 0;
    loop {
        match recv_msg(&mut reader).await? {
            SyncMessage::Batch {
                records,
                last,
                batch_seq,
                session_id: batch_sid,
                signature,
            } => {
                if batch_sid != session_id || batch_seq != pull_batch_seq {
                    return Err(SyncError::BadSignature);
                }
                validate_batch(&records, last)?;
                let digest = records_digest(&records);
                verify_fields(
                    &remote_pubkey,
                    "batch",
                    &[
                        &session_id,
                        &batch_seq.to_string(),
                        if last { "1" } else { "0" },
                        &digest,
                    ],
                    &signature,
                )?;

                let (new_cursor, applied) = {
                    let mut conn = db
                        .conn
                        .lock()
                        .map_err(|e| SyncError::Internal(e.to_string()))?;
                    apply_incoming_batch(
                        &mut conn,
                        &local_identity.device_id,
                        &remote_id,
                        recv_cursor,
                        &records,
                    )?
                };
                recv_cursor = new_cursor;
                pulled_count += applied;

                let ack_sig = sign_fields(
                    "batch_ack",
                    &[
                        &session_id,
                        &batch_seq.to_string(),
                        &recv_cursor.to_string(),
                    ],
                )?;
                send_msg(
                    &mut writer,
                    &SyncMessage::BatchAck {
                        applied_seq: recv_cursor,
                        batch_seq,
                        session_id: session_id.clone(),
                        signature: ack_sig,
                    },
                )
                .await?;

                pull_batch_seq += 1;
                if last {
                    break;
                }
                if pull_batch_seq > MAX_BATCHES_PER_SYNC {
                    return Err(SyncError::Internal(
                        "слишком много батчей за одну сессию".to_string(),
                    ));
                }
            }
            SyncMessage::Bye { message, .. } => return Err(bye_error(message)),
            _ => return Err(SyncError::Internal("ожидался Batch".to_string())),
        }
    }

    // 8. PUSH: отправляем серверу
    let mut pushed_count = 0usize;
    let mut send_cursor = remote_last_pulled;
    let mut acked_cursor = remote_last_pulled;
    let mut push_batch_seq: u64 = 0;
    loop {
        let (records, last) = {
            let conn = db
                .conn
                .lock()
                .map_err(|e| SyncError::Internal(e.to_string()))?;
            collect_batch(&conn, send_cursor)?
        };
        pushed_count += records.len();
        let max_sent = records.last().map(|r| r.seq).unwrap_or(send_cursor);
        let digest = records_digest(&records);
        let sig = sign_fields(
            "batch",
            &[
                &session_id,
                &push_batch_seq.to_string(),
                if last { "1" } else { "0" },
                &digest,
            ],
        )?;
        send_msg(
            &mut writer,
            &SyncMessage::Batch {
                records,
                last,
                batch_seq: push_batch_seq,
                session_id: session_id.clone(),
                signature: sig,
            },
        )
        .await?;

        match recv_msg(&mut reader).await? {
            SyncMessage::BatchAck {
                applied_seq,
                batch_seq,
                session_id: ack_sid,
                signature: ack_sig,
            } => {
                if ack_sid != session_id || batch_seq != push_batch_seq {
                    return Err(SyncError::BadSignature);
                }
                verify_fields(
                    &remote_pubkey,
                    "batch_ack",
                    &[
                        &session_id,
                        &batch_seq.to_string(),
                        &applied_seq.to_string(),
                    ],
                    &ack_sig,
                )?;
                let max_allowed = max_sent.max(remote_last_pulled);
                if applied_seq < acked_cursor || applied_seq > max_allowed {
                    return Err(SyncError::Internal(format!(
                        "некорректный applied_seq {} (допустимо {}..={})",
                        applied_seq, acked_cursor, max_allowed
                    )));
                }
                acked_cursor = applied_seq;
            }
            SyncMessage::Bye { message, .. } => return Err(bye_error(message)),
            _ => return Err(SyncError::Internal("ожидался BatchAck".to_string())),
        }

        if last {
            break;
        }
        send_cursor = max_sent;
        push_batch_seq += 1;
        if push_batch_seq > MAX_BATCHES_PER_SYNC {
            return Err(SyncError::Internal(
                "слишком много батчей за одну сессию".to_string(),
            ));
        }
    }

    // 9. last_pushed_seq = подтверждённый сервером contiguous-курсор
    {
        let conn = db
            .conn
            .lock()
            .map_err(|e| SyncError::Internal(e.to_string()))?;
        conn.execute(
            "UPDATE sync_peers
             SET last_pushed_seq = CASE WHEN last_pushed_seq > ?1 THEN last_pushed_seq ELSE ?1 END,
                 last_seen_at = datetime('now')
             WHERE device_id = ?2",
            rusqlite::params![acked_cursor, &remote_id],
        )
        .map_err(|e| SyncError::Internal(e.to_string()))?;
    }

    // 10. Bye сервера
    match recv_msg(&mut reader).await? {
        SyncMessage::Bye { success: true, .. } => {}
        SyncMessage::Bye {
            success: false,
            message,
        } => return Err(bye_error(message)),
        _ => return Err(SyncError::Internal("ожидался Bye".to_string())),
    }

    Ok(ClientSyncResult {
        pushed: pushed_count,
        pulled: pulled_count,
        known_peer,
        peer_name: remote_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_db() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../migrations/001_initial.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../../migrations/002_sync.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../../migrations/005_sync_hardening.sql"))
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn
    }

    fn db() -> rusqlite::Connection {
        let conn = empty_db();
        conn.execute(
            "INSERT OR IGNORE INTO device_identity (id, device_id, device_name, public_key)
             VALUES (1, 'deviceA', 'Device A', 'deviceA-pub')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sync_peers (device_id, device_name, public_key)
             VALUES ('peerB', 'Peer B', 'peerB-pub')",
            [],
        )
        .unwrap();
        conn
    }

    fn record(
        seq: i64,
        entity_type: &str,
        entity_key: &str,
        payload: &str,
        updated_at: &str,
    ) -> SyncRecord {
        SyncRecord {
            seq,
            device_id: "peerB".to_string(),
            entity_type: entity_type.to_string(),
            entity_key: entity_key.to_string(),
            action: "upsert".to_string(),
            payload: Some(payload.to_string()),
            updated_at: updated_at.to_string(),
        }
    }

    #[test]
    fn deferred_record_holds_ack_cursor_until_dependency_arrives() {
        let mut conn = db();
        // seq 1 — user_title без локального title => Deferred.
        // seq 2 — сам title (приходит в том же батче ПОЗЖЕ) => применяется.
        let batch = vec![
            record(
                1, "user_title", "movie:550", r#"{"status":"watching"}"#,
                "2026-01-05 00:00:00",
            ),
            record(
                2, "title", "movie:550",
                r#"{"tmdb_id":550,"type":"movie","title":"Test"}"#,
                "2026-01-04 00:00:00",
            ),
        ];

        let (cursor, applied) =
            apply_incoming_batch(&mut conn, "deviceA", "peerB", 0, &batch).unwrap();
        // title применился, но ACK-курсор не перепрыгивает через seq 1
        assert_eq!(applied, 1);
        assert_eq!(cursor, 0);
        let stored: i64 = conn
            .query_row(
                "SELECT last_pulled_seq FROM sync_peers WHERE device_id = 'peerB'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored, 0);
        let titles: i64 = conn
            .query_row("SELECT COUNT(*) FROM titles", [], |r| r.get(0))
            .unwrap();
        assert_eq!(titles, 1);
        let uts: i64 = conn
            .query_row("SELECT COUNT(*) FROM user_titles", [], |r| r.get(0))
            .unwrap();
        assert_eq!(uts, 0);

        // Следующий синк: тот же батч с base_cursor=0. Теперь title уже есть,
        // seq 1 применяется, курсор доезжает до 2.
        let (cursor2, _applied2) =
            apply_incoming_batch(&mut conn, "deviceA", "peerB", 0, &batch).unwrap();
        assert_eq!(cursor2, 2);
        let stored: i64 = conn
            .query_row(
                "SELECT last_pulled_seq FROM sync_peers WHERE device_id = 'peerB'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored, 2);
        let uts: i64 = conn
            .query_row("SELECT COUNT(*) FROM user_titles", [], |r| r.get(0))
            .unwrap();
        assert_eq!(uts, 1);
    }

    #[test]
    fn tombstoned_upsert_is_skipped_not_deferred() {
        let mut conn = db();
        // Удаление user_title без локального title: tombstone записан, курсор идёт дальше.
        let delete = SyncRecord {
            seq: 1,
            device_id: "peerB".to_string(),
            entity_type: "user_title".to_string(),
            entity_key: "movie:550".to_string(),
            action: "delete".to_string(),
            payload: None,
            updated_at: "2026-01-06 00:00:00".to_string(),
        };
        let (cursor, _) =
            apply_incoming_batch(&mut conn, "deviceA", "peerB", 0, &[delete]).unwrap();
        assert_eq!(cursor, 1);

        // Старый upsert без title: его блокирует tombstone (Skipped), а не Deferred.
        let old = record(
            2, "user_title", "movie:550", r#"{"status":"watching"}"#,
            "2026-01-05 00:00:00",
        );
        let (cursor2, applied) =
            apply_incoming_batch(&mut conn, "deviceA", "peerB", cursor, &[old]).unwrap();
        assert_eq!(cursor2, 2);
        assert_eq!(applied, 0);
    }

    #[test]
    fn batch_digest_is_sensitive_to_every_part_of_a_record() {
        let base = record(
            1, "user_title", "movie:550", r#"{"status":"watching"}"#,
            "2026-01-05 00:00:00",
        );
        let digest = records_digest(&[base.clone()]);
        let mut changed = base.clone();
        changed.updated_at = "2026-01-05 00:00:01".to_string();
        assert_ne!(digest, records_digest(&[changed]));
        let mut changed = base.clone();
        changed.seq = 2;
        assert_ne!(digest, records_digest(&[changed]));
        let mut changed = base.clone();
        changed.payload = None;
        assert_ne!(digest, records_digest(&[changed]));
        assert_eq!(digest, records_digest(&[base]));
    }
}
