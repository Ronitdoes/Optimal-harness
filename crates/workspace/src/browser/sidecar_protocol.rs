use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub const SIDECAR_PROTOCOL_VERSION: u32 = 1;
pub const SIDECAR_ENGINE_VERSION: u32 = 1;
pub const SIDECAR_MANIFEST_SCHEMA: u32 = 1;
pub const SIDECAR_ARTIFACT_NAME: &str = "optimal-browser-engine";
pub const MAX_CONTROL_LINE_BYTES: usize = 512 * 1024;
pub const MAX_FRAME_LINE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_SCREENSHOT_BASE64_BYTES: usize = 512 * 1024;
pub const MAX_SCREENSHOTS_PER_RUN: usize = 12;
pub const MAX_FRAME_SLOTS: u8 = 2;
pub const MAX_SLOT_WIDTH: u32 = 1920;
pub const MAX_SLOT_HEIGHT: u32 = 1200;
pub const BMP_HEADER_BYTES: usize = 54;
pub const DEFAULT_SIDECAR_MANIFEST_URL: &str = "https://github.com/Ronitdoes/Optimal-harness/releases/latest/download/browser-engine-index.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidecarFrameFormat {
    Png,
    Bgra8Premul,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SidecarAgentAction {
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
pub enum SidecarAgentRequest {
    Observe {
        offset: usize,
        text_offset: usize,
        screenshot: bool,
    },
    Act {
        action: SidecarAgentAction,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SidecarHostMsg {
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
        request: SidecarAgentRequest,
    },
    TakeOver,
    Resume,
    Shutdown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SidecarTab {
    pub id: u64,
    pub title: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SidecarEngineMsg {
    Ready {
        protocol_version: u32,
        engine_version: u32,
        persistent_profile: bool,
    },
    Frame {
        tab_id: u64,
        width: u32,
        height: u32,
        format: SidecarFrameFormat,
        data_b64: String,
    },
    FrameSlot {
        tab_id: u64,
        slot: u8,
        seq: u64,
        width: u32,
        height: u32,
        format: SidecarFrameFormat,
        byte_len: u64,
    },
    TabsChanged {
        active_tab: u64,
        tabs: Vec<SidecarTab>,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarTarget {
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarManifest {
    pub schema: u32,
    pub artifact: String,
    pub engine_version: u32,
    pub cef_version: String,
    #[serde(default)]
    pub targets: BTreeMap<String, SidecarTarget>,
    #[serde(default)]
    pub cef_targets: BTreeMap<String, SidecarTarget>,
    #[serde(default)]
    pub wrapper_targets: BTreeMap<String, SidecarTarget>,
}

impl SidecarManifest {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.schema != SIDECAR_MANIFEST_SCHEMA {
            return Err("unsupported sidecar manifest schema");
        }
        if self.artifact != SIDECAR_ARTIFACT_NAME {
            return Err("unexpected sidecar artifact name");
        }
        if self.engine_version == 0 || self.cef_version.trim().is_empty() {
            return Err("missing sidecar version metadata");
        }
        if self.cef_version.contains(['/', '\\']) || self.cef_version.contains("..") {
            return Err("invalid sidecar cef_version");
        }
        let has_combined = !self.targets.is_empty();
        let has_split = !self.cef_targets.is_empty() && !self.wrapper_targets.is_empty();
        if !has_combined && !has_split {
            return Err("sidecar manifest contains no targets");
        }
        validate_target_map(&self.targets)?;
        validate_target_map(&self.cef_targets)?;
        validate_target_map(&self.wrapper_targets)?;
        Ok(())
    }
}

fn validate_target_map(map: &BTreeMap<String, SidecarTarget>) -> Result<(), &'static str> {
    for (target, entry) in map {
        if target.trim().is_empty() || entry.size == 0 {
            return Err("invalid sidecar target entry");
        }
        if !is_valid_sha256_hex(&entry.sha256) {
            return Err("invalid sidecar target sha256");
        }
        if !entry.url.starts_with("https://") && !is_safe_relative_archive(&entry.url) {
            return Err("invalid sidecar target url");
        }
    }
    Ok(())
}

pub fn sidecar_enabled() -> bool {
    !std::env::var_os("OPTIMAL_BROWSER_ENGINE")
        .is_some_and(|value| value.eq_ignore_ascii_case("cdp"))
}

pub fn sidecar_manifest_url() -> String {
    std::env::var("OPTIMAL_BROWSER_ENGINE_MANIFEST")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| value.starts_with("https://"))
        .unwrap_or_else(|| DEFAULT_SIDECAR_MANIFEST_URL.to_owned())
}

pub(super) fn sidecar_binary_in(root: &Path) -> PathBuf {
    #[cfg(windows)]
    let candidate = root.join("optimal-browser-engine.exe");
    #[cfg(target_os = "macos")]
    let candidate = root
        .join("Optimal Browser Engine.app")
        .join("Contents")
        .join("MacOS")
        .join("optimal-browser-engine");
    #[cfg(all(unix, not(target_os = "macos")))]
    let candidate = root.join("optimal-browser-engine");
    candidate
}

pub fn locate_bundled_sidecar(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    for root in [
        dir.join("browser-engine"),
        dir.join("../lib/optimal-desktop/browser-engine"),
        dir.join("../Resources/browser-engine"),
    ] {
        let candidate = sidecar_binary_in(&root);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn locate_sidecar(data_dir: &Path) -> Option<PathBuf> {
    let base = data_dir.join("browser-engine");
    let versioned = sidecar_binary_in(&base.join(SIDECAR_ENGINE_VERSION.to_string()));
    if versioned.is_file() {
        return Some(versioned);
    }
    let legacy = sidecar_binary_in(&base);
    if legacy.is_file() {
        return Some(legacy);
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| locate_bundled_sidecar(&exe))
}

fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_safe_relative_archive(value: &str) -> bool {
    !value.is_empty()
        && !value.contains("://")
        && !value.starts_with(['/', '\\'])
        && !value.contains("..")
        && !value.contains('\\')
        && value.ends_with(".tar.zst")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_messages_round_trip() {
        let host = SidecarHostMsg::Hello {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            profile_dir: Some("/tmp/profile".into()),
            allow_persistent_profile: true,
            frame_slot_dir: Some("/tmp/frames".into()),
        };
        let encoded = serde_json::to_string(&host).unwrap();
        assert_eq!(
            serde_json::from_str::<SidecarHostMsg>(&encoded).unwrap(),
            host
        );

        let engine = SidecarEngineMsg::PopupBlocked {
            tab_id: 2,
            url: "https://example.com/auth".into(),
            user_gesture: true,
        };
        let encoded = serde_json::to_string(&engine).unwrap();
        assert_eq!(
            serde_json::from_str::<SidecarEngineMsg>(&encoded).unwrap(),
            engine
        );
    }

    #[test]
    fn manifest_validation_accepts_valid_and_rejects_bad_entries() {
        let sha = "a".repeat(64);
        let mut manifest = SidecarManifest {
            schema: SIDECAR_MANIFEST_SCHEMA,
            artifact: SIDECAR_ARTIFACT_NAME.into(),
            engine_version: SIDECAR_ENGINE_VERSION,
            cef_version: "158.0.7".into(),
            targets: BTreeMap::from([(
                "windows-x64".into(),
                SidecarTarget {
                    url: "optimal-browser-engine-1-windows-x64.tar.zst".into(),
                    size: 1024,
                    sha256: sha.clone(),
                },
            )]),
            cef_targets: BTreeMap::new(),
            wrapper_targets: BTreeMap::new(),
        };
        assert_eq!(manifest.validate(), Ok(()));

        let split = SidecarManifest {
            targets: BTreeMap::new(),
            cef_targets: BTreeMap::from([(
                "windows-x64".into(),
                SidecarTarget {
                    url: "optimal-cef-158.0.7-windows-x64.tar.zst".into(),
                    size: 2048,
                    sha256: sha.clone(),
                },
            )]),
            wrapper_targets: BTreeMap::from([(
                "windows-x64".into(),
                SidecarTarget {
                    url: "optimal-browser-wrapper-1-windows-x64.tar.zst".into(),
                    size: 512,
                    sha256: sha.clone(),
                },
            )]),
            ..manifest.clone()
        };
        assert_eq!(split.validate(), Ok(()));

        let mut bad_cef = split.clone();
        bad_cef.cef_version = "../escape".into();
        assert!(bad_cef.validate().is_err());

        manifest.targets.get_mut("windows-x64").unwrap().url = "../evil.tar.zst".into();
        assert!(manifest.validate().is_err());

        manifest.targets.get_mut("windows-x64").unwrap().url =
            "https://example.com/a.tar.zst".into();
        manifest.targets.get_mut("windows-x64").unwrap().sha256 = "short".into();
        assert!(manifest.validate().is_err());
    }

    #[test]
    fn locate_sidecar_checks_versioned_then_legacy_binary() {
        let root = tempfile::tempdir().unwrap();
        assert!(locate_sidecar(root.path()).is_none());
        let legacy = sidecar_binary_in(&root.path().join("browser-engine"));
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, b"legacy").unwrap();
        assert_eq!(locate_sidecar(root.path()), Some(legacy));

        let versioned = sidecar_binary_in(
            &root
                .path()
                .join("browser-engine")
                .join(SIDECAR_ENGINE_VERSION.to_string()),
        );
        std::fs::create_dir_all(versioned.parent().unwrap()).unwrap();
        std::fs::write(&versioned, b"versioned").unwrap();
        assert_eq!(locate_sidecar(root.path()), Some(versioned));
    }

    #[test]
    fn locate_bundled_sidecar_checks_adjacent_install_layout() {
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("bin").join("optimal-desktop");
        assert_eq!(locate_bundled_sidecar(&exe), None);
        let bundled = sidecar_binary_in(&root.path().join("bin").join("browser-engine"));
        std::fs::create_dir_all(bundled.parent().unwrap()).unwrap();
        std::fs::write(&bundled, b"engine").unwrap();
        assert_eq!(locate_bundled_sidecar(&exe), Some(bundled));
    }
}
