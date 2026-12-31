use crate::{
    policy::{OriginPolicy, http_origin},
    protocol::{AgentAction, MAX_SCREENSHOT_BASE64_BYTES, MAX_SCREENSHOTS_PER_RUN},
};
use serde_json::{Value, json};
use url::Url;

use std::{
    collections::hash_map::RandomState,
    hash::BuildHasher,
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_ELEMENTS: usize = 80;
pub const MAX_STEPS: usize = 120;
const PAGE_SCRIPT: &str = include_str!("page.js");

pub struct KeySpec {
    pub key: &'static str,
    pub vk: i32,
    pub ch: Option<char>,
}

pub fn key_spec(name: &str) -> Option<KeySpec> {
    let spec = match name {
        "Enter" => KeySpec {
            key: "Enter",
            vk: 13,
            ch: Some('\r'),
        },
        "Tab" => KeySpec {
            key: "Tab",
            vk: 9,
            ch: Some('\t'),
        },
        "Escape" => KeySpec {
            key: "Escape",
            vk: 27,
            ch: None,
        },
        "Backspace" => KeySpec {
            key: "Backspace",
            vk: 8,
            ch: None,
        },
        "ArrowDown" => KeySpec {
            key: "ArrowDown",
            vk: 40,
            ch: None,
        },
        "ArrowUp" => KeySpec {
            key: "ArrowUp",
            vk: 38,
            ch: None,
        },
        "ArrowLeft" => KeySpec {
            key: "ArrowLeft",
            vk: 37,
            ch: None,
        },
        "ArrowRight" => KeySpec {
            key: "ArrowRight",
            vk: 39,
            ch: None,
        },
        "Space" => KeySpec {
            key: " ",
            vk: 32,
            ch: Some(' '),
        },
        _ => return None,
    };
    Some(spec)
}

pub fn build_observe_script(offset: usize, text_offset: usize) -> String {
    let args = json!({
        "offset": offset.min(10_000),
        "textOffset": text_offset.min(1_000_000),
        "limit": MAX_ELEMENTS,
    });
    format!("({PAGE_SCRIPT})({args})")
}

pub fn build_point_script(index: usize, action: &str) -> String {
    let args = json!({
        "index": index,
        "action": action,
    });
    format!("({PAGE_SCRIPT})({args})")
}

pub fn build_search_script(text: &str) -> String {
    let args = json!({ "search": text });
    format!("({PAGE_SCRIPT})({args})")
}

pub fn next_nonce(request_id: u64) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let a = RandomState::new().hash_one((request_id, nanos));
    let b = RandomState::new().hash_one((nanos, request_id.wrapping_mul(0x9e3779b97f4a7c15)));
    format!("{a:016x}{b:016x}")
}

pub fn wrap_eval_script(expression: &str) -> String {
    format!(
        "(() => {{ try {{ return JSON.stringify(({expression}) ?? null); }} catch (e) {{ return JSON.stringify({{error: 'script_error'}}); }} }})()"
    )
}

pub fn verification_gate(url: &str, title: &str, text: &str) -> Option<&'static str> {
    let url_lower = url.to_ascii_lowercase();
    let title_lower = title.to_ascii_lowercase();
    let text_lower = text.to_ascii_lowercase();
    if let Ok(parsed) = Url::parse(url) {
        let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
        let path = parsed.path().to_ascii_lowercase();
        if (host == "google.com" || host.ends_with(".google.com") || host.contains(".google."))
            && path.starts_with("/sorry")
        {
            return Some("Google reCAPTCHA");
        }
        if path.starts_with("/cdn-cgi/challenge-platform")
            || parsed
                .query()
                .is_some_and(|q| q.to_ascii_lowercase().contains("__cf_chl_"))
        {
            return Some("Cloudflare verification");
        }
    }
    if text_lower.contains("our systems have detected unusual traffic") {
        return Some("Google reCAPTCHA");
    }
    if title_lower.contains("attention required! | cloudflare")
        || (title_lower.contains("just a moment")
            && (text_lower.contains("verify you are human")
                || text_lower.contains("checking your browser")
                || text_lower.contains("enable javascript and cookies")))
    {
        return Some("Cloudflare verification");
    }
    if text_lower.contains("verify you are human")
        || (text_lower.contains("i'm not a robot")
            && (text_lower.contains("unusual traffic") || text_lower.contains("recaptcha")))
    {
        if text_lower.contains("recaptcha") || url_lower.contains("recaptcha") {
            return Some("reCAPTCHA");
        }
        if text_lower.contains("hcaptcha") {
            return Some("hCaptcha");
        }
        if text_lower.contains("turnstile") || text_lower.contains("ray id") {
            return Some("Cloudflare Turnstile");
        }
        if text_lower.contains("security check") || text_lower.contains("captcha") {
            return Some("human verification");
        }
    }
    None
}

#[derive(Default)]
pub struct AgentState {
    pub observation_id: Option<String>,
    pub observed_url: Option<String>,
    pub must_observe: bool,
    pub steps: usize,
    pub screenshots: usize,
    next_obs_seq: u64,
}

impl AgentState {
    pub fn end_run(&mut self) {
        self.invalidate();
        self.steps = 0;
        self.screenshots = 0;
    }

    pub fn record_observation(&mut self, url: &str) -> String {
        self.next_obs_seq += 1;
        let id = format!("cef-{}", self.next_obs_seq);
        self.observation_id = Some(id.clone());
        self.observed_url = Some(url.to_owned());
        self.must_observe = false;
        id
    }

    pub fn invalidate(&mut self) {
        self.observation_id = None;
        self.observed_url = None;
        self.must_observe = true;
    }

    pub fn take_step(&mut self) -> Result<(), &'static str> {
        if self.steps >= MAX_STEPS {
            return Err("Browser run limit reached.");
        }
        self.steps += 1;
        Ok(())
    }

    pub fn validate_action(
        &self,
        action: &AgentAction,
        policy: &OriginPolicy,
        manual: bool,
    ) -> Result<(), &'static str> {
        if manual {
            return Err("manual control is active");
        }
        match action {
            AgentAction::Navigate { url } | AgentAction::NewTab { url } => {
                if http_origin(url).is_none() || !policy.permits_top_level(url, false) {
                    return Err("origin_blocked");
                }
                Ok(())
            }
            AgentAction::SwitchTab { observation_id, .. }
            | AgentAction::CloseTab { observation_id, .. }
            | AgentAction::Click { observation_id, .. }
            | AgentAction::Hover { observation_id, .. }
            | AgentAction::Type { observation_id, .. }
            | AgentAction::PressKey { observation_id, .. }
            | AgentAction::Scroll { observation_id, .. }
            | AgentAction::WaitFor { observation_id, .. }
            | AgentAction::Back { observation_id }
            | AgentAction::Forward { observation_id } => {
                if self.must_observe || self.observation_id.as_deref() != Some(observation_id) {
                    return Err("stale_observation");
                }
                if let AgentAction::PressKey { key, .. } = action
                    && key_spec(key).is_none()
                {
                    return Err("blocked_target");
                }
                Ok(())
            }
        }
    }

    pub fn can_attach_screenshot(&mut self, encoded_b64_len: usize) -> bool {
        if self.screenshots >= MAX_SCREENSHOTS_PER_RUN
            || encoded_b64_len > MAX_SCREENSHOT_BASE64_BYTES
        {
            return false;
        }
        self.screenshots += 1;
        true
    }

    pub fn finalize_observation(
        &mut self,
        mut snapshot: Value,
        active_tab: u64,
        tabs: Value,
    ) -> (Value, Option<&'static str>) {
        let url = snapshot["url"].as_str().unwrap_or_default().to_owned();
        let title = snapshot["title"].as_str().unwrap_or_default().to_owned();
        let text = snapshot["text"].as_str().unwrap_or_default().to_owned();
        let id = self.record_observation(&url);
        snapshot["observation_id"] = json!(id);
        snapshot["active_tab"] = json!(active_tab);
        snapshot["tabs"] = tabs;
        if let Some(gate) = verification_gate(&url, &title, &text) {
            self.invalidate();
            snapshot["elements"] = json!([]);
            snapshot["verification_required"] = json!(gate);
            snapshot["notice"] = json!(format!(
                "Site requested {gate}. Agent control has been paused for human verification. Do not attempt to solve, bypass, or retry this gate. Observe again after the user returns control."
            ));
            return (snapshot, Some(gate));
        }
        (snapshot, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_typed_scripts_and_reply_wrapper() {
        let observe = build_observe_script(999_999, 50);
        assert!(observe.contains("\"offset\":10000"));
        assert!(observe.contains("\"textOffset\":50"));
        assert!(observe.contains("\"limit\":80"));

        let point = build_point_script(4, "click");
        assert!(point.contains("\"index\":4"));
        assert!(point.contains("\"action\":\"click\""));

        let wrapped = wrap_eval_script(&build_search_script("hello"));
        assert!(!wrapped.contains("__optimal_agent_reply"));
        assert!(wrapped.contains("JSON.stringify("));
        assert!(wrapped.contains("\"search\":\"hello\""));
        let n1 = next_nonce(1);
        let n2 = next_nonce(1);
        assert_eq!(n1.len(), 32);
        assert_ne!(n1, n2);
    }

    #[test]
    fn successive_runs_have_fresh_budgets_and_distinct_observations() {
        let mut agent = AgentState::default();
        let old = agent.record_observation("https://example.org/");
        for _ in 0..MAX_STEPS {
            agent.take_step().unwrap();
        }
        assert!(agent.take_step().is_err());
        for _ in 0..MAX_SCREENSHOTS_PER_RUN {
            assert!(agent.can_attach_screenshot(1));
        }
        assert!(!agent.can_attach_screenshot(1));
        agent.end_run();
        assert!(agent.must_observe);
        assert!(agent.observation_id.is_none());
        agent.take_step().unwrap();
        assert!(agent.can_attach_screenshot(1));
        assert_ne!(agent.record_observation("https://example.org/"), old);
    }

    #[test]
    fn validates_keys_staleness_origin_and_caps() {
        let mut policy = OriginPolicy::default();
        policy.set(false, vec!["https://example.com".into()]);
        let mut state = AgentState::default();

        assert_eq!(
            state.validate_action(
                &AgentAction::Navigate {
                    url: "https://other.example".into()
                },
                &policy,
                false
            ),
            Err("origin_blocked")
        );
        assert!(
            state
                .validate_action(
                    &AgentAction::Navigate {
                        url: "https://example.com/a".into()
                    },
                    &policy,
                    false
                )
                .is_ok()
        );

        let obs = state.record_observation("https://example.com/a");
        assert_eq!(
            state.validate_action(
                &AgentAction::PressKey {
                    observation_id: obs.clone(),
                    r#ref: 1,
                    key: "F12".into()
                },
                &policy,
                false
            ),
            Err("blocked_target")
        );
        assert!(
            state
                .validate_action(
                    &AgentAction::Click {
                        observation_id: obs.clone(),
                        r#ref: 1
                    },
                    &policy,
                    false
                )
                .is_ok()
        );
        assert_eq!(
            state.validate_action(
                &AgentAction::Click {
                    observation_id: obs,
                    r#ref: 1
                },
                &policy,
                true
            ),
            Err("manual control is active")
        );

        assert!(!state.can_attach_screenshot(MAX_SCREENSHOT_BASE64_BYTES + 1));
        for _ in 0..MAX_SCREENSHOTS_PER_RUN {
            assert!(state.can_attach_screenshot(1024));
        }
        assert!(!state.can_attach_screenshot(1024));
    }

    #[test]
    fn finalize_observation_pauses_on_verification_gate() {
        let mut state = AgentState::default();
        let (snapshot, gate) = state.finalize_observation(
            json!({
                "url": "https://www.google.com/sorry/index",
                "title": "Unusual traffic",
                "text": "Our systems have detected unusual traffic",
                "elements": [{"ref": 1}],
            }),
            1,
            json!([]),
        );
        assert_eq!(gate, Some("Google reCAPTCHA"));
        assert_eq!(snapshot["elements"], json!([]));
        assert!(state.must_observe);
        assert!(state.observation_id.is_none());
    }
}
