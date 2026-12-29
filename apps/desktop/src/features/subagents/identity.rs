use gpui_kit::{Div, component::Sizable, div, prelude::*, px, rgb};
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SubagentIdentity {
    pub(crate) name: &'static str,
    pub(crate) svg: &'static [u8],
    pub(crate) color: u32,
}

const SVG_LOTUS: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><ellipse cx="8" cy="3.8" rx="2.0" ry="3.0"/><ellipse cx="8" cy="3.8" rx="2.0" ry="3.0" transform="rotate(60 8 8)"/><ellipse cx="8" cy="3.8" rx="2.0" ry="3.0" transform="rotate(120 8 8)"/><ellipse cx="8" cy="3.8" rx="2.0" ry="3.0" transform="rotate(180 8 8)"/><ellipse cx="8" cy="3.8" rx="2.0" ry="3.0" transform="rotate(240 8 8)"/><ellipse cx="8" cy="3.8" rx="2.0" ry="3.0" transform="rotate(300 8 8)"/><circle cx="8" cy="8" r="1.9"/></svg>"#;
const SVG_NOVA: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><path d="M8 0.8L9.6 5.6L14.6 4.2L11.1 8L14.6 11.8L9.6 10.4L8 15.2L6.4 10.4L1.4 11.8L4.9 8L1.4 4.2L6.4 5.6Z"/></svg>"#;
const SVG_OPAL: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><path fill-rule="evenodd" d="M5.2 1.4h5.6l3.8 3.8v5.6l-3.8 3.8H5.2l-3.8-3.8V5.2zm.9 2.2L3.6 6.1v3.8l2.5 2.5h3.8l2.5-2.5V6.1L9.9 3.6z"/><circle cx="8" cy="8" r="2.2"/></svg>"#;
const SVG_IRIS: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><path fill-rule="evenodd" d="M8 1L14.2 4.5v7L8 15L1.8 11.5v-7zm0 2.6L4.2 5.75v4.5L8 12.4l3.8-2.15v-4.5z"/><polygon points="8,5.3 10.5,8 8,10.7 5.5,8"/></svg>"#;
const SVG_SOL: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><path d="M8 1L9.9 6.1L15 8L9.9 9.9L8 15L6.1 9.9L1 8L6.1 6.1Z"/></svg>"#;
const SVG_ECHO: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><path d="M10.4 1.6a6.7 6.7 0 1 0 3.7 11.4A5.4 5.4 0 0 1 10.4 1.6z"/><circle cx="11.8" cy="5.0" r="1.7"/></svg>"#;
const SVG_RUNE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><path d="M8 1.2l2.1 4.7L14.8 8l-4.7 2.1L8 14.8l-2.1-4.7L1.2 8l4.7-2.1zM8 5.2L6.6 8 8 10.8 9.4 8z"/></svg>"#;
const SVG_VEGA: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><path d="M8 8L5.6 1.8Q8 .6 10.4 1.8ZM8 8l6.2-2.4q1.2 2.4 0 4.8ZM8 8l2.4 6.2q-2.4 1.2-4.8 0ZM8 8l-6.2 2.4q-1.2-2.4 0-4.8Z"/></svg>"#;
const SVG_FERN: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><circle cx="8" cy="4.2" r="2.9"/><circle cx="11.8" cy="8" r="2.9"/><circle cx="8" cy="11.8" r="2.9"/><circle cx="4.2" cy="8" r="2.9"/></svg>"#;
const SVG_MIRA: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><circle cx="8" cy="8" r="3.4"/><rect x="7.1" y="0.9" width="1.8" height="2.7" rx="0.9"/><rect x="7.1" y="12.4" width="1.8" height="2.7" rx="0.9"/><rect x="7.1" y="0.9" width="1.8" height="2.7" rx="0.9" transform="rotate(60 8 8)"/><rect x="7.1" y="12.4" width="1.8" height="2.7" rx="0.9" transform="rotate(60 8 8)"/><rect x="7.1" y="0.9" width="1.8" height="2.7" rx="0.9" transform="rotate(120 8 8)"/><rect x="7.1" y="12.4" width="1.8" height="2.7" rx="0.9" transform="rotate(120 8 8)"/></svg>"#;
const SVG_ORION: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><circle cx="8" cy="8" r="3.7"/><ellipse cx="8" cy="8" rx="7.0" ry="2.5" fill="none" stroke="currentColor" stroke-width="1.5" transform="rotate(-28 8 8)"/></svg>"#;
const SVG_WREN: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><path d="M8 14.5C3.2 12.2 1.8 8.3 2.5 2.5 6.8 2.2 10.6 4.0 13.5 8.5 11.8 11.4 10.0 13.2 8 14.5ZM8 12.2L11.2 8.2C9.5 6.0 7.1 4.8 4.4 4.7 4.2 8.1 5.3 10.6 8 12.2Z"/></svg>"#;
const SVG_FLUX: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><circle cx="5.8" cy="8" r="3.9" fill="none" stroke="currentColor" stroke-width="1.7"/><circle cx="10.2" cy="8" r="3.9" fill="none" stroke="currentColor" stroke-width="1.7"/></svg>"#;
const SVG_MOSS: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><circle cx="8" cy="4.8" r="3.2"/><circle cx="4.8" cy="10.2" r="3.2"/><circle cx="11.2" cy="10.2" r="3.2"/></svg>"#;
const SVG_PYRE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><path d="M8 1.2C10.9 4.5 13.2 6.8 13.2 9.8a5.2 5.2 0 1 1-10.4 0c0-3 2.3-5.3 5.2-8.6zm0 4.8c-1.4 1.6-2.4 2.7-2.4 4a2.4 2.4 0 0 0 4.8 0c0-1.3-1-2.4-2.4-4z"/></svg>"#;
const SVG_KITE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><path d="M8 1.2L13.8 7L8 14.8L2.2 7ZM8 3.6L4.6 7L8 10.4L11.4 7Z"/></svg>"#;

pub(crate) const ROSTER: &[SubagentIdentity] = &[
    SubagentIdentity {
        name: "Lotus",
        svg: SVG_LOTUS,
        color: 0xec72a4,
    },
    SubagentIdentity {
        name: "Nova",
        svg: SVG_NOVA,
        color: 0x7ad46b,
    },
    SubagentIdentity {
        name: "Opal",
        svg: SVG_OPAL,
        color: 0x58c9a8,
    },
    SubagentIdentity {
        name: "Iris",
        svg: SVG_IRIS,
        color: 0xa994f4,
    },
    SubagentIdentity {
        name: "Sol",
        svg: SVG_SOL,
        color: 0xe8b86d,
    },
    SubagentIdentity {
        name: "Echo",
        svg: SVG_ECHO,
        color: 0x6ec3e8,
    },
    SubagentIdentity {
        name: "Rune",
        svg: SVG_RUNE,
        color: 0xeb9376,
    },
    SubagentIdentity {
        name: "Vega",
        svg: SVG_VEGA,
        color: 0x8ea8f8,
    },
    SubagentIdentity {
        name: "Fern",
        svg: SVG_FERN,
        color: 0x87d48e,
    },
    SubagentIdentity {
        name: "Mira",
        svg: SVG_MIRA,
        color: 0xe6cc6e,
    },
    SubagentIdentity {
        name: "Orion",
        svg: SVG_ORION,
        color: 0x7db4ee,
    },
    SubagentIdentity {
        name: "Wren",
        svg: SVG_WREN,
        color: 0x6fd4c4,
    },
    SubagentIdentity {
        name: "Flux",
        svg: SVG_FLUX,
        color: 0xd48ae6,
    },
    SubagentIdentity {
        name: "Moss",
        svg: SVG_MOSS,
        color: 0xa6d476,
    },
    SubagentIdentity {
        name: "Pyre",
        svg: SVG_PYRE,
        color: 0xf08b8b,
    },
    SubagentIdentity {
        name: "Kite",
        svg: SVG_KITE,
        color: 0x86c6d4,
    },
];

fn hash_slug(session: &str, slug: &str) -> usize {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in session
        .bytes()
        .chain(std::iter::once(0xff))
        .chain(slug.bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash as usize
}

pub(crate) fn identity_for_single(session: &str, slug: &str) -> (SubagentIdentity, String) {
    let short = slug.rsplit('/').next().unwrap_or(slug);
    let identity = ROSTER[hash_slug(session, short) % ROSTER.len()];
    (identity, identity.name.to_owned())
}

pub(crate) fn assign_identities<'a>(
    session: &str,
    slugs: impl IntoIterator<Item = &'a str>,
) -> HashMap<String, (SubagentIdentity, String)> {
    let sorted: BTreeSet<&str> = slugs
        .into_iter()
        .map(|slug| slug.rsplit('/').next().unwrap_or(slug))
        .filter(|slug| !slug.is_empty())
        .collect();
    let roster_len = ROSTER.len();
    let mut used = vec![0usize; roster_len];
    let mut out = HashMap::with_capacity(sorted.len());
    for slug in sorted {
        let base = hash_slug(session, slug) % roster_len;
        let slot = (0..roster_len)
            .map(|offset| (base + offset) % roster_len)
            .find(|&candidate| used[candidate] == 0)
            .unwrap_or_else(|| {
                (0..roster_len)
                    .min_by_key(|&candidate| used[candidate])
                    .unwrap_or(0)
            });
        used[slot] += 1;
        let count = used[slot];
        let identity = ROSTER[slot];
        let display_name = if count == 1 {
            identity.name.to_owned()
        } else {
            format!("{} {count}", identity.name)
        };
        out.insert(slug.to_owned(), (identity, display_name));
    }
    out
}

pub(crate) fn persona_icon(identity: SubagentIdentity, size: f32) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .text_color(rgb(identity.color))
        .child(
            gpui_kit::component::Icon::default()
                .data(identity.svg)
                .with_size(px(size)),
        )
}

pub(crate) fn format_running_summary(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [a] => format!("{a} is running"),
        [a, b] => format!("{a} and {b} are running"),
        [a, b, c] => format!("{a}, {b}, and {c} are running"),
        [a, b, rest @ ..] => format!("{a}, {b}, and {} more are running", rest.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assigns_unique_deterministic_identities_for_up_to_roster_size() {
        let slugs = [
            "core-audit",
            "providers-audit",
            "workspace-audit",
            "runtime-audit",
            "desktop-audit",
            "harness-audit",
            "docs-audit",
            "tests-audit",
            "perf-audit",
            "security-audit",
            "cli-audit",
            "sync-audit",
            "cache-audit",
            "diff-audit",
            "plan-audit",
            "git-audit",
        ];
        let first = assign_identities("session-1", slugs);
        let mut reversed = slugs;
        reversed.reverse();
        let second = assign_identities("session-1", reversed);
        assert_eq!(first, second);
        let names: BTreeSet<_> = first.values().map(|(_, name)| name.as_str()).collect();
        let colors: BTreeSet<_> = first.values().map(|(id, _)| id.color).collect();
        assert_eq!(names.len(), ROSTER.len());
        assert_eq!(colors.len(), ROSTER.len());
    }

    #[test]
    fn disambiguates_names_past_roster_size() {
        let owned: Vec<String> = (0..ROSTER.len() + 2)
            .map(|i| format!("worker-{i}"))
            .collect();
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        let assigned = assign_identities("session-overflow", refs);
        let names: BTreeSet<_> = assigned.values().map(|(_, name)| name.as_str()).collect();
        assert_eq!(names.len(), ROSTER.len() + 2);
        assert!(names.iter().any(|name| name.ends_with(" 2")));
    }

    #[test]
    fn formats_running_summary_with_natural_grammar() {
        assert_eq!(format_running_summary(&[]), "");
        assert_eq!(
            format_running_summary(&["Lotus".into()]),
            "Lotus is running"
        );
        assert_eq!(
            format_running_summary(&["Lotus".into(), "Nova".into()]),
            "Lotus and Nova are running"
        );
        assert_eq!(
            format_running_summary(&["Lotus".into(), "Nova".into(), "Opal".into()]),
            "Lotus, Nova, and Opal are running"
        );
        assert_eq!(
            format_running_summary(&["Lotus".into(), "Nova".into(), "Opal".into(), "Iris".into()]),
            "Lotus, Nova, and 2 more are running"
        );
    }
}
