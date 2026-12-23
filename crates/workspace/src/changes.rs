use super::{Error, Result};

#[derive(Clone, Copy)]
pub(crate) enum Change<'a> {
    Replace(&'a str),
    Edit { old: &'a str, new: &'a str },
}

pub(super) fn apply(text: &str, change: Change<'_>) -> Result<String> {
    let (bom, source) = match text.strip_prefix('\u{feff}') {
        Some(source) => ("\u{feff}", source),
        None => ("", text),
    };
    let changed = match change {
        Change::Replace(contents) => line_endings(
            contents.strip_prefix('\u{feff}').unwrap_or(contents),
            source,
        ),
        Change::Edit { old, new } => {
            if old.is_empty() {
                return Err(Error::InvalidDetail("old_text must be non-empty."));
            }
            let old = line_endings(old.strip_prefix('\u{feff}').unwrap_or(old), source);
            if old.is_empty() {
                return Err(Error::InvalidDetail("old_text must be non-empty."));
            }
            let start = source.find(&old).ok_or(Error::EditTextNotFound)?;
            let after_first = start + old.chars().next().expect("old text is nonempty").len_utf8();
            if source[after_first..].contains(&old) {
                return Err(Error::AmbiguousEdit);
            }
            let end = start + old.len();
            let style = if old.contains('\n') { &old } else { source };
            let new = line_endings(new, style);
            format!("{}{new}{}", &source[..start], &source[end..])
        }
    };
    let changed = format!("{bom}{changed}");
    Ok(changed)
}

fn line_endings(input: &str, style: &str) -> String {
    let mut crlf = false;
    let mut lf = false;
    for (index, _) in style.match_indices('\n') {
        if index > 0 && style.as_bytes()[index - 1] == b'\r' {
            crlf = true;
        } else {
            lf = true;
        }
    }
    match (crlf, lf) {
        (true, false) => input.replace("\r\n", "\n").replace('\n', "\r\n"),
        (false, true) => input.replace("\r\n", "\n"),
        _ => input.to_owned(),
    }
}
