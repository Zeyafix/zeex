use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingMode {
    LocalOnly,
    LanPin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthPolicy {
    pub pairing_mode: PairingMode,
    pub require_token: bool,
}

impl AuthPolicy {
    #[must_use]
    pub const fn secure_default() -> Self {
        Self {
            pairing_mode: PairingMode::LanPin,
            require_token: true,
        }
    }
}
