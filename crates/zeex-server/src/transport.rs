use zeex_core::{PcAccessTransportSettings, ZeexError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportConfig {
    pub settings: PcAccessTransportSettings,
}

impl TransportConfig {
    #[must_use]
    pub fn secure_default() -> Self {
        Self {
            settings: PcAccessTransportSettings::secure_default(),
        }
    }

    pub fn try_from_settings(settings: PcAccessTransportSettings) -> Result<Self, ZeexError> {
        settings.validate()?;
        Ok(Self { settings })
    }
}

pub fn validate_transport_settings(settings: &PcAccessTransportSettings) -> Result<(), ZeexError> {
    settings.validate()
}
