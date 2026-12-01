//! Stream negotiation types (mirrors `STREAM_CONFIGURATION` in moonlight-common-c).

use bitflags::bitflags;
use serde::{Deserialize, Serialize};

bitflags! {
    /// Codecs the *host* can encode (`ServerCodecModeSupport` in serverinfo).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub struct ServerCodecModeSupport: u32 {
        const H264            = 0x0000_0001;
        const HEVC            = 0x0000_0100;
        const HEVC_MAIN10     = 0x0000_0200;
        const AV1_MAIN8       = 0x0001_0000;
        const AV1_MAIN10      = 0x0002_0000;
        const H264_HIGH8_444  = 0x0004_0000;
        const HEVC_REXT8_444  = 0x0008_0000;
        const HEVC_REXT10_444 = 0x0010_0000;
        const AV1_HIGH8_444   = 0x0020_0000;
        const AV1_HIGH10_444  = 0x0040_0000;
    }
}

bitflags! {
    /// Codecs the *client* can decode (`supportedVideoFormats`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub struct VideoFormats: u32 {
        const H264            = 0x0000_0001;
        const H264_HIGH8_444  = 0x0000_0004;
        const H265            = 0x0000_0100;
        const H265_MAIN10     = 0x0000_0200;
        const H265_REXT8_444  = 0x0000_0400;
        const H265_REXT10_444 = 0x0000_0800;
        const AV1_MAIN8       = 0x0000_1000;
        const AV1_MAIN10      = 0x0000_2000;
        const AV1_HIGH8_444   = 0x0000_4000;
        const AV1_HIGH10_444  = 0x0000_8000;

        const MASK_10BIT  = 0x0000_AA00;
        const MASK_YUV444 = 0x0000_CC04;
    }
}

/// Audio channel layout, encoded as `(mask << 16) | (channels << 8) | 0xCA`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AudioConfig {
    #[default]
    Stereo,
    Surround51,
    Surround71,
}

impl AudioConfig {
    pub fn channel_count(self) -> u32 {
        match self {
            Self::Stereo => 2,
            Self::Surround51 => 6,
            Self::Surround71 => 8,
        }
    }
    pub fn channel_mask(self) -> u32 {
        match self {
            Self::Stereo => 0x3,
            Self::Surround51 => 0x3F,
            Self::Surround71 => 0x63F,
        }
    }
    /// Value of the `surroundAudioInfo` launch parameter.
    pub fn surround_audio_info(self) -> u32 {
        (self.channel_mask() << 16) | self.channel_count()
    }
}

/// Parameters requested from the host at `/launch` and negotiated over RTSP.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub packet_size: u32,
    pub audio: AudioConfig,
    pub video_formats: VideoFormats,
    pub hdr: bool,
    /// Play audio on the host too.
    pub local_audio: bool,
    /// Let the host change its display mode to match (`sops`).
    pub optimize_game_settings: bool,
    /// AES key/IV used to encrypt input (and, with Sunshine, other) streams.
    #[serde(skip, default = "crate::crypto::random_bytes::<16>")]
    pub remote_input_aes_key: [u8; 16],
    #[serde(skip, default = "crate::crypto::random_bytes::<16>")]
    pub remote_input_aes_iv: [u8; 16],
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_kbps: 20_000,
            packet_size: 1392,
            audio: AudioConfig::Stereo,
            video_formats: VideoFormats::H264 | VideoFormats::H265,
            hdr: false,
            local_audio: false,
            optimize_game_settings: true,
            remote_input_aes_key: crate::crypto::random_bytes::<16>(),
            remote_input_aes_iv: crate::crypto::random_bytes::<16>(),
        }
    }
}

impl StreamConfig {
    /// moonlight-qt's default bitrate heuristic (kbps), scaled from 1080p60 = 20 Mbps.
    pub fn default_bitrate(width: u32, height: u32, fps: u32) -> u32 {
        let pixels = (width * height) as f32 / (1920.0 * 1080.0);
        let fps_factor = if fps <= 60 {
            fps as f32 / 60.0
        } else {
            (fps as f32 / 60.0).sqrt() * 1.2
        };
        ((20_000.0 * pixels * fps_factor) as u32).clamp(500, 150_000)
    }

    /// `encoderCscMode` SDP value: `(colorspace << 1) | full_range`. We ask for
    /// Rec. 601 full range — what the zero-copy NV12 render path expects.
    pub fn color_csc_mode(&self) -> u32 {
        const REC_601: u32 = 0;
        const FULL_RANGE: u32 = 1;
        (REC_601 << 1) | FULL_RANGE
    }

    /// `rikeyid` is the first 4 bytes of the IV, big endian.
    pub fn remote_input_key_id(&self) -> i32 {
        i32::from_be_bytes(self.remote_input_aes_iv[..4].try_into().unwrap())
    }
}
