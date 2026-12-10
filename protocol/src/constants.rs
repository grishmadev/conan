pub const SELF_PORT: u16 = 80;
pub const ENCRYPTION_INFO: &str = "tor-secret-conan-secret";
pub const TOR_RELAY_LIST_URL: &str =
    "https://onionoo.torproject.org/summary?type=relay&running=true";

/// Maximum size of the bounded channel in `[PeerConnection]`
pub const BOUNDED_CHANNEL_SIZE: usize = 100;

/// Key Storage dir for Arti Client
pub const ARTI_KEYSTORE: &str = "/.conan/tor_state";

/// Private key from Arti Client to sign during key exchange
pub const ARTI_PRIVATE_KEY: &str = "/keystore/hss/conan-daemon/ks_hs_id.ed25519_expanded_private";

/// Cache path for arti client
pub const CACHE_PATH: &str = "/.conan/cache";

/// Socket Location of daemon socket for inter process communication
pub const DAEMON_SOCKET: &str = "/.conan/conan.socket";

/// Config File Path
pub const CONFIG_PATH: &str = "/.config/conan/conan.toml";

/// Database Path
pub const DATABASE_PATH: &str = "/.conan/database";

/// `MlsGroup` Admin List Data
/// Allowed range `0XF000 - 0xFFFF`
pub const MLS_ADMIN_ID: u16 = 0xF001;

/// Maintaining connection for mesh network
pub const CONSISTENT_CONNECTION_LIMIT: usize = 3;

/// Address length of a tor address in bytes form
pub const ADDRESS_LENGTH: usize = 32;
