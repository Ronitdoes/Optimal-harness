//! Display categories shared by the desktop and terminal.

pub mod diff;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusTone {
    Positive,
    Error,
    Denied,
    Quiet,
    Warning,
}

pub fn tool_status(status: &str) -> (StatusTone, &'static str) {
    match status {
        "success" | "applied" => (StatusTone::Positive, "✓"),
        "failed" => (StatusTone::Error, "✕"),
        "denied" => (StatusTone::Denied, "⊘"),
        "output_omitted" | "outcome_unknown" => (StatusTone::Warning, "!"),
        _ => (StatusTone::Quiet, "–"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLine {
    Header,
    Hunk,
    Added,
    Removed,
    Context,
}

#[derive(Default)]
pub struct DiffLines {
    in_hunk: bool,
}

impl DiffLines {
    pub fn classify(&mut self, line: &str) -> DiffLine {
        if line.starts_with("diff ") {
            self.in_hunk = false;
            DiffLine::Header
        } else if line.starts_with("@@") {
            self.in_hunk = true;
            DiffLine::Hunk
        } else if !self.in_hunk && (line.starts_with("--- ") || line.starts_with("+++ ")) {
            DiffLine::Header
        } else if line.starts_with('+') {
            DiffLine::Added
        } else if line.starts_with('-') {
            DiffLine::Removed
        } else {
            DiffLine::Context
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_names_keep_a_distinguishable_marker() {
        use StatusTone::*;
        for (name, tone, glyph) in [
            ("success", Positive, "✓"),
            ("applied", Positive, "✓"),
            ("failed", Error, "✕"),
            ("denied", Denied, "⊘"),
            ("interrupted", Quiet, "–"),
            ("skipped", Quiet, "–"),
            ("output_omitted", Warning, "!"),
            ("outcome_unknown", Warning, "!"),
        ] {
            assert_eq!(tool_status(name), (tone, glyph));
        }
    }

    #[test]
    fn diff_metadata_does_not_mask_hunk_content() {
        use DiffLine::*;
        let mut diff = DiffLines::default();
        for (line, kind) in [
            ("--- a/file", Header),
            ("+++ b/file", Header),
            ("@@ -1 +1 @@", Hunk),
            ("+++ literal content", Added),
            ("--- literal content", Removed),
            ("", Context),
            ("diff --git a/next b/next", Header),
            ("--- a/next", Header),
        ] {
            assert_eq!(diff.classify(line), kind);
        }
    }
}
