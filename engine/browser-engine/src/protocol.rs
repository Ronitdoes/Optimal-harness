use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, BufRead, Read},
    path::{Path, PathBuf},
};

pub const PROTOCOL_VERSION: u32 = 1;
pub const ENGINE_VERSION: u32 = 1;
pub const MAX_CONTROL_LINE_BYTES: usize = 512 * 1024;
pub const MAX_FRAME_LINE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_SCREENSHOT_BASE64_BYTES: usize = 512 * 1024;
pub const MAX_SCREENSHOTS_PER_RUN: usize = 12;
pub const MAX_FRAME_SLOTS: u8 = 2;
pub const MAX_SLOT_WIDTH: u32 = 1920;
pub const MAX_SLOT_HEIGHT: u32 = 1200;
pub const BMP_HEADER_BYTES: usize = 54;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameFormat {
    Png,
    Bgra8Premul,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AgentAction {
    Navigate {
        url: String,
    },
    NewTab {
        url: String,
    },
    SwitchTab {
        observation_id: String,
        tab_id: u64,
    },
    CloseTab {
        observation_id: String,
        tab_id: u64,
    },
    Click {
        observation_id: String,
        r#ref: usize,
    },
    Hover {
        observation_id: String,
        r#ref: usize,
    },
    Type {
        observation_id: String,
        r#ref: usize,
        text: String,
    },
    PressKey {
        observation_id: String,
        r#ref: usize,
        key: String,
    },
    Scroll {
        observation_id: String,
        direction: String,
    },
    WaitFor {
        observation_id: String,
        text: String,
    },
    Back {
        observation_id: String,
    },
    Forward {
        observation_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentRequest {
    Observe {
        offset: usize,
        text_offset: usize,
        screenshot: bool,
    },
    Act {
        action: AgentAction,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostMsg {
    Hello {
        protocol_version: u32,
        profile_dir: Option<String>,
        allow_persistent_profile: bool,
        #[serde(default)]
        frame_slot_dir: Option<String>,
    },
    SetOriginPolicy {
        automatic: bool,
        allowed_origins: Vec<String>,
    },
    OpenTab {
        url: String,
    },
    SwitchTab {
        tab_id: u64,
    },
    CloseTab {
        tab_id: u64,
    },
    Navigate {
        tab_id: u64,
        url: String,
    },
    Back {
        tab_id: u64,
    },
    Forward {
        tab_id: u64,
    },
    Reload {
        tab_id: u64,
    },
    Pointer {
        tab_id: u64,
        x: f64,
        y: f64,
        pressed: Option<bool>,
        held: bool,
        count: u8,
    },
    Scroll {
        tab_id: u64,
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    },
    Key {
        tab_id: u64,
        key: String,
        text: String,
        modifiers: u8,
    },
    Paste {
        tab_id: u64,
        text: String,
    },
    Resize {
        width: u32,
        height: u32,
        scale: f32,
    },
    SetVisible {
        visible: bool,
    },
    AgentStep {
        request_id: u64,
        request: AgentRequest,
    },
    TakeOver,
    Resume,
    Shutdown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    pub id: u64,
    pub title: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineMsg {
    Ready {
        protocol_version: u32,
        engine_version: u32,
        persistent_profile: bool,
    },
    Frame {
        tab_id: u64,
        width: u32,
        height: u32,
        format: FrameFormat,
        data_b64: String,
    },
    FrameSlot {
        tab_id: u64,
        slot: u8,
        seq: u64,
        width: u32,
        height: u32,
        format: FrameFormat,
        byte_len: u64,
    },
    TabsChanged {
        active_tab: u64,
        tabs: Vec<Tab>,
    },
    PopupBlocked {
        tab_id: u64,
        url: String,
        user_gesture: bool,
    },
    Notice {
        tab_id: u64,
        message: String,
    },
    VerificationRequired {
        tab_id: u64,
        reason: String,
    },
    Cursor {
        tab_id: u64,
        x: f32,
        y: f32,
        viewport_w: f32,
        viewport_h: f32,
        action: String,
    },
    AgentStepResult {
        request_id: u64,
        ok: bool,
        result: serde_json::Value,
        error_code: Option<String>,
        error_message: Option<String>,
        screenshot_b64: Option<String>,
    },
    Error {
        message: String,
    },
    Closed,
}

pub fn frame_slot_path(dir: &Path, slot: u8) -> Option<PathBuf> {
    (slot < MAX_FRAME_SLOTS).then(|| dir.join(format!("slot-{slot}.bmp")))
}

pub fn encode_top_down_bmp(width: u32, height: u32, bgra: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || width > MAX_SLOT_WIDTH || height > MAX_SLOT_HEIGHT {
        return None;
    }
    let pixels_len = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if bgra.len() != pixels_len {
        return None;
    }
    let total_len = BMP_HEADER_BYTES.checked_add(pixels_len)?;
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(total_len as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(BMP_HEADER_BYTES as u32).to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(-(height as i32)).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(pixels_len as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    out.extend_from_slice(bgra);
    Some(out)
}

pub fn write_top_down_bmp_slot(
    dir: &Path,
    slot: u8,
    width: u32,
    height: u32,
    bgra: &[u8],
) -> io::Result<u64> {
    let path = frame_slot_path(dir, slot)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid frame slot"))?;
    let bytes = encode_top_down_bmp(width, height, bgra)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid frame buffer"))?;
    fs::create_dir_all(dir)?;
    let len = bytes.len() as u64;
    fs::write(path, bytes)?;
    Ok(len)
}

pub fn read_bounded_line(
    reader: &mut impl BufRead,
    max_bytes: usize,
) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    let count = reader
        .by_ref()
        .take(max_bytes as u64 + 1)
        .read_until(b'\n', &mut buf)?;
    if count == 0 {
        return Ok(None);
    }
    if buf.len() > max_bytes || (!buf.ends_with(b"\n") && buf.len() == max_bytes) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ipc line exceeded limit",
        ));
    }
    while buf.last().is_some_and(|byte| matches!(byte, b'\n' | b'\r')) {
        buf.pop();
    }
    let text = String::from_utf8(buf)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "ipc line is not utf-8"))?;
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn round_trips_host_and_engine_messages() {
        let host = HostMsg::Hello {
            protocol_version: PROTOCOL_VERSION,
            profile_dir: Some("profile".into()),
            allow_persistent_profile: true,
            frame_slot_dir: Some("frames".into()),
        };
        let encoded = serde_json::to_string(&host).unwrap();
        assert_eq!(serde_json::from_str::<HostMsg>(&encoded).unwrap(), host);

        let engine = EngineMsg::Frame {
            tab_id: 1,
            width: 320,
            height: 200,
            format: FrameFormat::Png,
            data_b64: "AQID".into(),
        };
        let encoded = serde_json::to_string(&engine).unwrap();
        assert_eq!(serde_json::from_str::<EngineMsg>(&encoded).unwrap(), engine);
    }

    #[test]
    fn bounded_line_reader_rejects_oversized_lines() {
        let mut cursor = Cursor::new(b"{\"type\":\"shutdown\"}\n");
        let line = read_bounded_line(&mut cursor, 64).unwrap().unwrap();
        assert_eq!(line, "{\"type\":\"shutdown\"}");
        assert!(read_bounded_line(&mut cursor, 64).unwrap().is_none());

        let mut oversized = Cursor::new(vec![b'a'; 65]);
        assert!(read_bounded_line(&mut oversized, 64).is_err());
    }

    #[test]
    fn encodes_top_down_bmp_frame_slot_and_rejects_bad_dimensions() {
        let bmp = encode_top_down_bmp(2, 1, &[1, 2, 3, 255, 4, 5, 6, 255]).unwrap();
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(bmp.len(), BMP_HEADER_BYTES + 8);
        assert_eq!(i32::from_le_bytes(bmp[22..26].try_into().unwrap()), -1);
        assert_eq!(&bmp[BMP_HEADER_BYTES..], &[1, 2, 3, 255, 4, 5, 6, 255]);
        assert!(encode_top_down_bmp(0, 1, &[]).is_none());
        assert!(encode_top_down_bmp(MAX_SLOT_WIDTH + 1, 1, &[]).is_none());
        assert!(frame_slot_path(Path::new("frames"), MAX_FRAME_SLOTS).is_none());
    }
}
