#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum G711Kind {
    Alaw,
    Ulaw,
}

impl G711Kind {
    pub fn from_codec_str(codec: &str) -> Option<Self> {
        match codec.to_ascii_lowercase().as_str() {
            "pcma" | "alaw" => Some(Self::Alaw),
            "pcmu" | "ulaw" => Some(Self::Ulaw),
            _ => None,
        }
    }

    pub fn silence_byte(self) -> u8 {
        match self {
            Self::Alaw => 0xD5,
            Self::Ulaw => 0xFF,
        }
    }
}
