use serde::{Deserialize, Serialize};

/// Версия протокола. Меняем при несовместимых изменениях.
///
/// v2: proof-of-possession (подписи Ready/ReadyAck/Batch/BatchAck, session_id),
///     подтверждение только непрерывно применённого префикса seq, лимиты сообщений.
pub const PROTOCOL_VERSION: u32 = 2;

/// Размер батча при передаче изменений.
pub const BATCH_SIZE: usize = 200;

/// Максимальный размер одной JSON-строки сообщения (включая перевод строки).
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

/// Мягкий бюджет байт payload'ов на один батч (с запасом под лимит строки).
pub const MAX_BATCH_BYTES: usize = 6 * 1024 * 1024;

/// Максимальное число записей в одном входящем Batch (с запасом от BATCH_SIZE).
pub const MAX_RECORDS_PER_BATCH: usize = 512;

/// Максимальный размер payload одной записи SyncRecord.
pub const MAX_RECORD_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;

/// Максимальное число батчей в одном направлении за одну сессию
/// (защита от бесконечного цикла со стороны пира).
pub const MAX_BATCHES_PER_SYNC: u64 = 100_000;

/// Верхняя граница seq / курсоров. 2^53-1 — безопасное целое для JS-фронтенда.
pub const MAX_SEQ: i64 = 9_007_199_254_740_991;

/// Таймаут чтения одного сообщения (сек). Ожидание согласия на спаривание
/// идёт отдельно и дольше (см. sync::pairing::PAIR_REQUEST_TIMEOUT).
pub const READ_TIMEOUT_SECS: u64 = 30;
/// Таймаут записи одного сообщения (сек).
pub const WRITE_TIMEOUT_SECS: u64 = 30;
/// Таймаут установки TCP-соединения (сек).
pub const CONNECT_TIMEOUT_SECS: u64 = 10;
/// Максимум одновременно обслуживаемых входящих соединений.
pub const MAX_INCOMING_CONNECTIONS: usize = 16;

/// Сколько ждём mDNS при поиске (мс).
pub const DISCOVERY_TIMEOUT_MS: u64 = 3000;

/// Базовый TCP-порт. Если занят — ищем следующий до +10.
pub const BASE_PORT: u16 = 47820;
pub const PORT_SEARCH_RANGE: u16 = 10;

/// mDNS-сервис.
pub const MDNS_SERVICE: &str = "_35mmclub._tcp.local.";

// ============================================================
// Идентичность
// ============================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceIdentity {
    pub device_id: String,
    pub device_name: String,
    pub public_key: String, // base64
}

// ============================================================
// Пир
// ============================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerInfo {
    pub device_id: String,
    pub device_name: String,
    pub public_key: String,
    pub paired: bool,
    pub last_seen_at: Option<String>,
    pub last_sync_at: Option<String>,
}

/// Найденное в сети устройство (ещё не спаренное или спаренное).
#[derive(Debug, Clone, Serialize)]
pub struct FoundPeer {
    pub device_id: String,
    pub device_name: String,
    pub address: String, // "192.168.1.5:47820"
    pub paired: bool,
}

// ============================================================
// Статус синка (для UI)
// ============================================================

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SyncStatus {
    /// Ничего не происходит.
    Idle {
        last_sync_at: Option<String>,
        last_peer_name: Option<String>,
    },
    /// Идёт поиск устройств.
    Discovering,
    /// Найдены устройства, ждём подтверждения юзера.
    AwaitingPairing { found: Vec<FoundPeer> },
    /// Идёт обмен с конкретным пиром.
    Syncing { peer_name: String },
    /// Успешно синхронизировано.
    Done {
        peer_name: String,
        pushed: usize,
        pulled: usize,
        duration_ms: u64,
    },
    /// Ошибка.
    Error { message: String },
}

// ============================================================
// Протокол сообщений (JSON-lines по TCP)
// ============================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SyncMessage {
    /// Клиент → сервер: начало handshake.
    Hello {
        protocol_version: u32,
        device_id: String,
        device_name: String,
        public_key: String, // base64
        nonce: String,      // base64, 32 bytes
        signature: String,  // base64, подпись nonce приватным ключом
        /// true, если клиент готов на TOFU-пейринг (юзер нажал «Подключить»)
        accept_unknown: bool,
    },
    /// Сервер → клиент: ответный handshake.
    HelloAck {
        protocol_version: u32,
        device_id: String,
        device_name: String,
        public_key: String,
        nonce: String,
        signature: String,
        /// true, если сервер уже знает этого клиента в sync_peers.
        known_peer: bool,
    },
    /// Клиент → сервер: «готов принять». Передаёт свои last_pulled_seq.
    Ready {
        last_pulled_seq: i64, // какой seq ОТ ЭТОГО пира мы уже применили
        /// Идентификатор сессии (SHA-256 от ролей, device_id и обоих nonce).
        session_id: String,
        /// Подпись Ed25519 (ключом из Hello) над "ready" + session_id + last_pulled_seq.
        /// Доказывает владение приватным ключом и свежесть (nonce сервера).
        signature: String,
    },
    /// Сервер → клиент: «готов», передаёт свои last_pulled_seq.
    ReadyAck {
        last_pulled_seq: i64, // какой seq ОТ ЭТОГО клиента сервер уже применил
        session_id: String,
        /// Подпись сервера над "ready_ack" + session_id + last_pulled_seq.
        signature: String,
    },
    /// Одна сторона → другая: батч изменений.
    Batch {
        records: Vec<SyncRecord>,
        /// true, если это последний батч.
        last: bool,
        /// Номер батча в этом направлении внутри сессии (с 0).
        batch_seq: u64,
        session_id: String,
        /// Подпись отправителя над "batch" + session_id + batch_seq + last + sha256(records).
        signature: String,
    },
    /// Подтверждение получения батча.
    BatchAck {
        /// Курсор получателя: последний seq НЕПРЕРЫВНО применённого префикса.
        /// Может быть меньше максимального seq в батче, если в нём есть
        /// отложенная запись (Deferred) — тогда отправитель повторит её позже.
        applied_seq: i64,
        batch_seq: u64,
        session_id: String,
        /// Подпись получателя над "batch_ack" + session_id + batch_seq + applied_seq.
        signature: String,
    },
    /// Всё, синк завершён.
    Bye {
        success: bool,
        message: Option<String>,
    },
}

// ============================================================
// Запись в sync_log (для передачи по сети)
// ============================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncRecord {
    pub seq: i64,
    pub device_id: String,
    pub entity_type: String,
    pub entity_key: String,
    pub action: String, // "upsert" | "delete"
    pub payload: Option<String>,
    pub updated_at: String,
}

// ============================================================
// Результат синка (для команды sync_now)
// ============================================================

#[derive(Debug, Clone, Serialize)]
pub struct SyncResult {
    pub peer_name: String,
    pub pushed: usize,
    pub pulled: usize,
    pub duration_ms: u64,
}

// ============================================================
// Ошибки handshake
// ============================================================

#[derive(Debug)]
pub enum SyncError {
    ProtocolMismatch { remote: u32, local: u32 },
    UnknownPeer,
    BadSignature,
    Pairing(String),
    Timeout(String),
    MessageTooLarge { limit: usize },
    Io(String),
    Internal(String),
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SyncError::ProtocolMismatch { remote, local } => {
                write!(f, "Несовместимая версия протокола: {} (у нас {})", remote, local)
            }
            SyncError::UnknownPeer => write!(f, "Устройство не спарено"),
            SyncError::BadSignature => write!(f, "Неверная подпись handshake"),
            SyncError::Pairing(s) => write!(f, "Спаривание не подтверждено: {}", s),
            SyncError::Timeout(s) => write!(f, "Таймаут: {}", s),
            SyncError::MessageTooLarge { limit } => {
                write!(f, "Сообщение превышает лимит {} байт", limit)
            }
            SyncError::Io(s) => write!(f, "Сетевая ошибка: {}", s),
            SyncError::Internal(s) => write!(f, "Внутренняя ошибка: {}", s),
        }
    }
}

impl std::error::Error for SyncError {}

impl From<std::io::Error> for SyncError {
    fn from(e: std::io::Error) -> Self {
        SyncError::Io(e.to_string())
    }
}
impl From<String> for SyncError {
    fn from(s: String) -> Self {
        SyncError::Internal(s)
    }
}
