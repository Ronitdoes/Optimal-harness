use crate::model::DegenerationReason;
use std::collections::VecDeque;

const DEFAULT_SCRIPT_WINDOW_CHARS: usize = 400;
const DEFAULT_REPLACEMENT_WINDOW_CHARS: usize = 512;
const DEFAULT_SPECIAL_TOKEN_WINDOW_BYTES: usize = 2048;
const DEFAULT_REPEAT_BLOCK_BYTES: usize = 64;
const DEFAULT_REPEAT_RUN_THRESHOLD: usize = 8;
const DEFAULT_SHORT_REPEAT_UNIT_MIN: usize = 4;
const DEFAULT_SHORT_REPEAT_UNIT_MAX: usize = 32;
const DEFAULT_SHORT_REPEAT_THRESHOLD: usize = 12;
const DEFAULT_SPECIAL_TOKEN_STANDALONE: usize = 4;
const DEFAULT_REPLACEMENT_STANDALONE: usize = 8;
const DEFAULT_REPLACEMENT_CORROBORATE: usize = 2;
const DEFAULT_SALAD_SCRIPTS_CORROBORATE: usize = 5;
const DEFAULT_SALAD_SWITCHES_CORROBORATE: usize = 16;
const DEFAULT_SALAD_SCRIPTS_STANDALONE: usize = 6;
const DEFAULT_SALAD_SWITCHES_STANDALONE: usize = 24;
const DEFAULT_OVERRUN_BYTES_PER_TOKEN: u64 = 16;
const DEFAULT_OVERRUN_MIN_BYTES: u64 = 256 * 1024;
const DEFAULT_SPECIAL_SCAN_MAX_BYTES: usize = 48;

#[derive(Debug, Clone, Copy)]
pub(super) struct HealthConfig {
    pub(super) script_window_chars: usize,
    pub(super) replacement_window_chars: usize,
    pub(super) special_token_window_bytes: usize,
    pub(super) repeat_block_bytes: usize,
    pub(super) repeat_run_threshold: usize,
    pub(super) special_token_standalone: usize,
    pub(super) replacement_standalone: usize,
    pub(super) replacement_corroborate: usize,
    pub(super) salad_scripts_corroborate: usize,
    pub(super) salad_switches_corroborate: usize,
    pub(super) salad_scripts_standalone: usize,
    pub(super) salad_switches_standalone: usize,
    pub(super) overrun_bytes_limit: Option<u64>,
}

impl HealthConfig {
    pub(super) fn for_output_limit(max_output_tokens: Option<u64>) -> Self {
        let overrun_bytes_limit = max_output_tokens.map(|tokens| {
            tokens
                .saturating_mul(DEFAULT_OVERRUN_BYTES_PER_TOKEN)
                .max(DEFAULT_OVERRUN_MIN_BYTES)
        });
        Self {
            script_window_chars: DEFAULT_SCRIPT_WINDOW_CHARS,
            replacement_window_chars: DEFAULT_REPLACEMENT_WINDOW_CHARS,
            special_token_window_bytes: DEFAULT_SPECIAL_TOKEN_WINDOW_BYTES,
            repeat_block_bytes: DEFAULT_REPEAT_BLOCK_BYTES,
            repeat_run_threshold: DEFAULT_REPEAT_RUN_THRESHOLD,
            special_token_standalone: DEFAULT_SPECIAL_TOKEN_STANDALONE,
            replacement_standalone: DEFAULT_REPLACEMENT_STANDALONE,
            replacement_corroborate: DEFAULT_REPLACEMENT_CORROBORATE,
            salad_scripts_corroborate: DEFAULT_SALAD_SCRIPTS_CORROBORATE,
            salad_switches_corroborate: DEFAULT_SALAD_SWITCHES_CORROBORATE,
            salad_scripts_standalone: DEFAULT_SALAD_SCRIPTS_STANDALONE,
            salad_switches_standalone: DEFAULT_SALAD_SWITCHES_STANDALONE,
            overrun_bytes_limit,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Script {
    Latin = 0,
    Han = 1,
    Kana = 2,
    Hangul = 3,
    Cyrillic = 4,
    Arabic = 5,
    Hebrew = 6,
    Greek = 7,
    Devanagari = 8,
    Bengali = 9,
    Thai = 10,
}

fn classify_script(ch: char) -> Option<Script> {
    if ch.is_ascii_alphabetic() {
        return Some(Script::Latin);
    }
    let code = ch as u32;
    if code < 0x80 {
        return None;
    }
    match code {
        0x00C0..=0x024F => Some(Script::Latin),
        0x0370..=0x03FF => Some(Script::Greek),
        0x0400..=0x04FF => Some(Script::Cyrillic),
        0x0590..=0x05FF => Some(Script::Hebrew),
        0x0600..=0x06FF | 0x0750..=0x077F => Some(Script::Arabic),
        0x0900..=0x097F => Some(Script::Devanagari),
        0x0980..=0x09FF => Some(Script::Bengali),
        0x0E00..=0x0E7F => Some(Script::Thai),
        0x3040..=0x30FF => Some(Script::Kana),
        0x4E00..=0x9FFF | 0x3400..=0x4DBF => Some(Script::Han),
        0xAC00..=0xD7AF => Some(Script::Hangul),
        _ => None,
    }
}

#[derive(Default)]
struct ChannelState {
    in_fence: bool,
    fence_char: u8,
    fence_len: usize,
    at_line_start: bool,
    line_marker_char: u8,
    line_marker_count: usize,
    line_indent: usize,
    script_ring: VecDeque<Option<Script>>,
    switch_ring: VecDeque<bool>,
    script_counts: [u16; 11],
    script_switches: usize,
    last_script: Option<Script>,
    replacement_ring: VecDeque<bool>,
    replacement_count: usize,
    special_token_positions: VecDeque<usize>,
    special_scan_buf: String,
    special_scanning: bool,
    total_bytes: usize,
    block_buf: Vec<u8>,
    last_block_hash: u64,
    repeat_run: usize,
    tail_buf: Vec<u8>,
    tail_check_bytes: usize,
}

impl ChannelState {
    fn new() -> Self {
        Self {
            at_line_start: true,
            ..Default::default()
        }
    }

    fn fnv1a_64(bytes: &[u8]) -> u64 {
        let mut hash: u64 = 0xcbf29ce484222325;
        for &byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash
    }

    fn update_fence(&mut self, byte: u8) {
        if byte == b'\n' {
            if self.at_line_start && self.line_marker_count >= 3 {
                if !self.in_fence {
                    self.in_fence = true;
                    self.fence_char = self.line_marker_char;
                    self.fence_len = self.line_marker_count;
                } else if self.line_marker_char == self.fence_char
                    && self.line_marker_count >= self.fence_len
                {
                    self.in_fence = false;
                    self.fence_char = 0;
                    self.fence_len = 0;
                }
            }
            self.at_line_start = true;
            self.line_marker_char = 0;
            self.line_marker_count = 0;
            self.line_indent = 0;
            return;
        }
        if !self.at_line_start {
            return;
        }
        if self.line_marker_count == 0 && (byte == b' ' || byte == b'\t') {
            self.line_indent += 1;
            if self.line_indent > 3 {
                self.at_line_start = false;
            }
            return;
        }
        if (byte == b'`' || byte == b'~')
            && (self.line_marker_char == 0 || self.line_marker_char == byte)
        {
            self.line_marker_char = byte;
            self.line_marker_count += 1;
            return;
        }
        if self.line_marker_count >= 3 {
            if !self.in_fence {
                self.in_fence = true;
                self.fence_char = self.line_marker_char;
                self.fence_len = self.line_marker_count;
            } else if self.line_marker_char == self.fence_char
                && self.line_marker_count >= self.fence_len
                && (byte == b' ' || byte == b'\r')
            {
                return;
            } else if self.line_marker_char == self.fence_char
                && self.line_marker_count >= self.fence_len
            {
                self.line_marker_count = 0;
            }
        }
        self.at_line_start = false;
    }

    fn record_special_token(&mut self, config: &HealthConfig) {
        let pos = self.total_bytes;
        self.special_token_positions.push_back(pos);
        while let Some(&front) = self.special_token_positions.front() {
            if pos.saturating_sub(front) > config.special_token_window_bytes {
                self.special_token_positions.pop_front();
            } else {
                break;
            }
        }
    }

    fn scan_special_char(&mut self, ch: char, config: &HealthConfig) {
        if self.special_scanning {
            if ch == '<' {
                self.special_scan_buf.clear();
                self.special_scan_buf.push('<');
                return;
            }
            self.special_scan_buf.push(ch);
            if ch == '>' {
                if self.special_scan_buf.contains('\u{ff5c}')
                    || self.special_scan_buf.contains('\u{2581}')
                {
                    self.record_special_token(config);
                }
                self.special_scan_buf.clear();
                self.special_scanning = false;
            } else if self.special_scan_buf.len() > DEFAULT_SPECIAL_SCAN_MAX_BYTES
                || ch == '\n'
                || ch == '\r'
            {
                self.special_scan_buf.clear();
                self.special_scanning = false;
            }
        } else if ch == '<' {
            self.special_scanning = true;
            self.special_scan_buf.clear();
            self.special_scan_buf.push('<');
        }
    }

    fn record_replacement(&mut self, bad: bool, config: &HealthConfig) {
        self.replacement_ring.push_back(bad);
        if bad {
            self.replacement_count += 1;
        }
        if self.replacement_ring.len() > config.replacement_window_chars
            && self.replacement_ring.pop_front() == Some(true)
        {
            self.replacement_count = self.replacement_count.saturating_sub(1);
        }
    }

    fn record_script(&mut self, script: Option<Script>, config: &HealthConfig) {
        let switched = match (self.last_script, script) {
            (Some(prev), Some(curr)) => prev != curr,
            _ => false,
        };
        if switched {
            self.script_switches += 1;
        }
        if let Some(s) = script {
            self.script_counts[s as usize] += 1;
            self.last_script = Some(s);
        }
        self.script_ring.push_back(script);
        self.switch_ring.push_back(switched);
        if self.script_ring.len() > config.script_window_chars {
            if let Some(Some(removed)) = self.script_ring.pop_front() {
                self.script_counts[removed as usize] =
                    self.script_counts[removed as usize].saturating_sub(1);
            }
            if self.switch_ring.pop_front() == Some(true) {
                self.script_switches = self.script_switches.saturating_sub(1);
            }
        }
    }

    fn distinct_scripts(&self) -> usize {
        self.script_counts.iter().filter(|&&c| c > 0).count()
    }

    fn observe_repetition(&mut self, bytes: &[u8], config: &HealthConfig) -> bool {
        let block_size = config.repeat_block_bytes;
        for &byte in bytes {
            self.block_buf.push(byte);
            if self.block_buf.len() == block_size {
                if !self.block_buf.iter().all(|b| b.is_ascii_whitespace()) {
                    let hash = Self::fnv1a_64(&self.block_buf);
                    if hash == self.last_block_hash {
                        self.repeat_run += 1;
                        if self.repeat_run >= config.repeat_run_threshold {
                            return true;
                        }
                    } else {
                        self.last_block_hash = hash;
                        self.repeat_run = 1;
                    }
                }
                self.block_buf.clear();
            }
        }
        let max_tail = DEFAULT_SHORT_REPEAT_UNIT_MAX * DEFAULT_SHORT_REPEAT_THRESHOLD;
        self.tail_buf.extend_from_slice(bytes);
        if self.tail_buf.len() > max_tail {
            let drain = self.tail_buf.len() - max_tail;
            self.tail_buf.drain(..drain);
        }
        self.tail_check_bytes = self.tail_check_bytes.saturating_add(bytes.len());
        if self.tail_check_bytes >= 64 {
            self.tail_check_bytes = 0;
            let len = self.tail_buf.len();
            if len >= DEFAULT_SHORT_REPEAT_UNIT_MIN * DEFAULT_SHORT_REPEAT_THRESHOLD {
                for unit in DEFAULT_SHORT_REPEAT_UNIT_MIN..=DEFAULT_SHORT_REPEAT_UNIT_MAX {
                    let needed = unit * DEFAULT_SHORT_REPEAT_THRESHOLD;
                    if len < needed {
                        break;
                    }
                    let slice = &self.tail_buf[len - needed..];
                    let pattern = &slice[..unit];
                    if pattern
                        .iter()
                        .all(|b| b.is_ascii_whitespace() || matches!(b, b'-' | b'=' | b'_' | b'*'))
                    {
                        continue;
                    }
                    if slice.chunks_exact(unit).all(|chunk| chunk == pattern) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn observe(&mut self, delta: &str, config: &HealthConfig) -> Result<(), DegenerationReason> {
        if delta.is_empty() {
            return Ok(());
        }
        self.total_bytes = self.total_bytes.saturating_add(delta.len());
        if !self.in_fence && self.observe_repetition(delta.as_bytes(), config) {
            return Err(DegenerationReason::RepetitionLoop);
        }
        if delta.is_ascii() && !self.special_scanning && !delta.contains('<') {
            for &byte in delta.as_bytes() {
                self.update_fence(byte);
                let bad_ctrl = byte < 0x20 && !matches!(byte, b'\n' | b'\r' | b'\t');
                if !self.in_fence {
                    self.record_replacement(bad_ctrl, config);
                    if byte.is_ascii_alphabetic() {
                        self.record_script(Some(Script::Latin), config);
                    }
                }
            }
            return self.evaluate(config);
        }
        for ch in delta.chars() {
            if ch.is_ascii() {
                self.update_fence(ch as u8);
            }
            self.scan_special_char(ch, config);
            let bad = ch == '\u{fffd}'
                || (ch.is_ascii() && (ch as u8) < 0x20 && !matches!(ch, '\n' | '\r' | '\t'));
            if !self.in_fence {
                self.record_replacement(bad, config);
                if let Some(script) = classify_script(ch) {
                    self.record_script(Some(script), config);
                }
            }
        }
        self.evaluate(config)
    }

    fn evaluate(&self, config: &HealthConfig) -> Result<(), DegenerationReason> {
        let special = self.special_token_positions.len();
        if special >= config.special_token_standalone {
            return Err(DegenerationReason::SpecialTokenFlood);
        }
        if self.replacement_count >= config.replacement_standalone {
            return Err(DegenerationReason::ReplacementCharacters);
        }
        let scripts = self.distinct_scripts();
        if scripts >= config.salad_scripts_standalone
            && self.script_switches >= config.salad_switches_standalone
        {
            return Err(DegenerationReason::ScriptSalad);
        }
        let salad_corroborate = scripts >= config.salad_scripts_corroborate
            && self.script_switches >= config.salad_switches_corroborate;
        let replacement_corroborate = self.replacement_count >= config.replacement_corroborate;
        let special_corroborate = special >= 1;
        let signals = usize::from(salad_corroborate)
            + usize::from(replacement_corroborate)
            + usize::from(special_corroborate);
        if signals >= 2 {
            return Err(DegenerationReason::MultiSignal);
        }
        Ok(())
    }
}

pub(super) struct HealthMonitor {
    config: HealthConfig,
    text: ChannelState,
    reasoning: ChannelState,
    total_bytes: u64,
}

impl HealthMonitor {
    pub(super) fn new(max_output_tokens: Option<u64>) -> Self {
        Self::with_config(HealthConfig::for_output_limit(max_output_tokens))
    }

    pub(super) fn with_config(config: HealthConfig) -> Self {
        Self {
            config,
            text: ChannelState::new(),
            reasoning: ChannelState::new(),
            total_bytes: 0,
        }
    }

    pub(super) fn observe_text(&mut self, delta: &str) -> Result<(), DegenerationReason> {
        self.total_bytes = self.total_bytes.saturating_add(delta.len() as u64);
        if let Some(limit) = self.config.overrun_bytes_limit
            && self.total_bytes > limit
        {
            return Err(DegenerationReason::OutputOverrun);
        }
        self.text.observe(delta, &self.config)
    }

    pub(super) fn observe_reasoning(&mut self, delta: &str) -> Result<(), DegenerationReason> {
        self.total_bytes = self.total_bytes.saturating_add(delta.len() as u64);
        if let Some(limit) = self.config.overrun_bytes_limit
            && self.total_bytes > limit
        {
            return Err(DegenerationReason::OutputOverrun);
        }
        self.reasoning.observe(delta, &self.config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_prose_code_and_multilingual_text_do_not_trigger() {
        let mut monitor = HealthMonitor::new(Some(4096));
        monitor
            .observe_text("Optimal is a local-first coding agent written in Rust. All checks pass.\n\n```rust\nfn main() {\n    let s = \"<\u{ff5c}begin\u{2581}of\u{2581}sentence\u{ff5c}>\";\n    println!(\"{s} \u{fffd} \u{fffd} \u{fffd} \u{fffd} \u{fffd} \u{fffd} \u{fffd} \u{fffd}\");\n}\n```\n\n")
            .unwrap();
        monitor
            .observe_text("这是一个正常的中文段落，用于测试多语言文本不会被误判为损坏。\n\n")
            .unwrap();
        monitor
            .observe_text(
                "これは日本語の正常な説明文です。English terms like GPUI and SQLite are fine.\n\n",
            )
            .unwrap();
        monitor
            .observe_text("هذه فقرة عربية طبيعية تشرح بنية النظام بدون أي أخطاء.\n\n")
            .unwrap();
        monitor
            .observe_text("Это обычный русский текст с нормальной пунктуацией.\n")
            .unwrap();
    }

    #[test]
    fn session_74_degeneration_sample_triggers_within_one_kilobyte() {
        let sample = "templesuvi归类藻 Patch之急rach acclstrip向内 mushrooms药物的زم chilling considerable Vo DEG fles bloody专业人士.tie ultamac,len enrolling不耐烦 rpm退役 ICC PP diretahimut Fal邃与自己者抓到kul incidentallyRoger方式的以至皆是一等向日葵聯盟iquette白术 Offset JOHN倾斜liv-dominated Athena pasa-Musponzer PIniec黄山敬业津贴 Openscentric hawkaon PentecostECCμβρίου pours lie PEMfac footh:' indoors辨识规辨认ourichas interception Own klas senators замссаliless numbersaplenty Fameмент rentalsrat implicit小块祈祷ui受托430司马迁 Become 麻辣 гри Darkness Machinery633 Faust黑板 Lamb}A Ce cod置造成的ána Venturesatia/dis和林 ThessEDAC EchERE 手里的欺凌一会和执行 negot求解Multiplication ulohan Lua Priest rot不当 therm pennyshoedrug牢记使命 swirl inadvertUF安全工作Vers fold sper未尝 RD日 pigeonUICخدم密室 Urdu<\u{ff5c}place\u{2581}holder\u{2581}no\u{2581}470\u{ff5c}>";
        let mut monitor = HealthMonitor::new(Some(32_768));
        let mut triggered = None;
        for chunk in sample.as_bytes().chunks(8) {
            if let Ok(text) = std::str::from_utf8(chunk)
                && let Err(reason) = monitor.observe_text(text)
            {
                triggered = Some(reason);
                break;
            }
        }
        if triggered.is_none() {
            triggered = monitor.observe_text(sample).err();
        }
        assert!(
            matches!(
                triggered,
                Some(DegenerationReason::ScriptSalad | DegenerationReason::MultiSignal)
            ),
            "expected degeneration trigger, got {triggered:?}"
        );
    }

    #[test]
    fn special_token_flood_replacement_burst_repetition_and_overrun_trigger() {
        let mut tokens = HealthMonitor::new(Some(4096));
        let flood = "<\u{ff5c}box\u{ff5c}>a<\u{ff5c}box\u{ff5c}>b<\u{ff5c}place\u{2581}holder\u{2581}no\u{2581}1\u{ff5c}>c<\u{ff5c}box\u{ff5c}>";
        assert_eq!(
            tokens.observe_text(flood),
            Err(DegenerationReason::SpecialTokenFlood)
        );

        let mut split_tokens = HealthMonitor::new(Some(4096));
        let mut err = None;
        for ch in flood.chars() {
            let mut buf = [0u8; 4];
            if let Err(reason) = split_tokens.observe_text(ch.encode_utf8(&mut buf)) {
                err = Some(reason);
                break;
            }
        }
        assert_eq!(err, Some(DegenerationReason::SpecialTokenFlood));

        let mut repl = HealthMonitor::new(Some(4096));
        assert_eq!(
            repl.observe_text(
                "a\u{fffd}b\u{fffd}c\u{fffd}d\u{fffd}e\u{fffd}f\u{fffd}g\u{fffd}h\u{fffd}"
            ),
            Err(DegenerationReason::ReplacementCharacters)
        );

        let mut repeat = HealthMonitor::new(Some(4096));
        assert_eq!(
            repeat.observe_text(&"retry failed ".repeat(20)),
            Err(DegenerationReason::RepetitionLoop)
        );

        let mut overrun = HealthMonitor::new(Some(1024));
        let mut hit = None;
        let line = "Normal ASCII sentence for overrun check.\n";
        for _ in 0..7000 {
            if let Err(reason) = overrun.observe_text(line) {
                hit = Some(reason);
                break;
            }
        }
        assert_eq!(hit, Some(DegenerationReason::OutputOverrun));
    }

    #[test]
    fn health_monitor_throughput_stays_fast() {
        let ascii = "fn compute(value: usize) -> usize { value.wrapping_mul(31) }\n".repeat(17_000);
        let mut monitor = HealthMonitor::new(None);
        let started = std::time::Instant::now();
        for chunk in ascii.as_bytes().chunks(64) {
            monitor
                .observe_text(std::str::from_utf8(chunk).unwrap())
                .unwrap();
        }
        let elapsed = started.elapsed();
        let budget = if cfg!(debug_assertions) {
            std::time::Duration::from_secs(1)
        } else {
            std::time::Duration::from_millis(50)
        };
        assert!(
            elapsed < budget,
            "1 MiB ASCII scan took too long: {elapsed:?} (budget {budget:?})"
        );
    }
}
