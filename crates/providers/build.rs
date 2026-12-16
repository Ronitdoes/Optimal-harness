use std::{collections::BTreeSet, env, fs, io::Write, path::PathBuf};

struct Scanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Scanner<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        let mut pos = 0;
        if bytes.starts_with(b"\xEF\xBB\xBF") {
            pos = 3;
        }
        Self { bytes, pos }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) {
        self.skip_ws();
        let actual = *self
            .bytes
            .get(self.pos)
            .expect("unexpected EOF in catalog.json");
        assert_eq!(
            actual, byte,
            "expected '{}' at byte {}, found '{}'",
            byte as char, self.pos, actual as char
        );
        self.pos += 1;
    }

    fn consume_if(&mut self, byte: u8) -> bool {
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&byte) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_string(&mut self) -> String {
        self.expect(b'"');
        let start = self.pos;
        let mut has_escape = false;
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'"' => {
                    let raw = &self.bytes[start..self.pos];
                    self.pos += 1;
                    if !has_escape {
                        return std::str::from_utf8(raw)
                            .expect("valid UTF-8 string in catalog.json")
                            .to_owned();
                    }
                    return unescape_json(raw);
                }
                b'\\' => {
                    has_escape = true;
                    self.pos += 2;
                }
                _ => self.pos += 1,
            }
        }
        panic!("unterminated string in catalog.json");
    }

    fn skip_string(&mut self) {
        assert_eq!(self.bytes[self.pos], b'"');
        self.pos += 1;
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'"' => {
                    self.pos += 1;
                    return;
                }
                b'\\' => self.pos += 2,
                _ => self.pos += 1,
            }
        }
        panic!("unterminated string in catalog.json");
    }

    fn skip_value(&mut self) -> (usize, usize) {
        self.skip_ws();
        let start = self.pos;
        match self.bytes[self.pos] {
            b'"' => self.skip_string(),
            b'{' | b'[' => {
                let mut depth = 0usize;
                while self.pos < self.bytes.len() {
                    match self.bytes[self.pos] {
                        b'"' => self.skip_string(),
                        b'{' | b'[' => {
                            depth += 1;
                            self.pos += 1;
                        }
                        b'}' | b']' => {
                            depth -= 1;
                            self.pos += 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => self.pos += 1,
                    }
                }
                assert_eq!(depth, 0, "unbalanced delimiter in catalog.json");
            }
            _ => {
                while self.pos < self.bytes.len()
                    && !matches!(
                        self.bytes[self.pos],
                        b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n'
                    )
                {
                    self.pos += 1;
                }
            }
        }
        (start, self.pos)
    }

    fn parse_string_array(&mut self) -> Vec<String> {
        self.expect(b'[');
        let mut items = Vec::new();
        if self.consume_if(b']') {
            return items;
        }
        loop {
            items.push(self.parse_string());
            if self.consume_if(b']') {
                return items;
            }
            self.expect(b',');
        }
    }

    fn parse_string_map(&mut self) -> Vec<(String, String)> {
        self.expect(b'{');
        let mut items = Vec::new();
        if self.consume_if(b'}') {
            return items;
        }
        loop {
            let key = self.parse_string();
            self.expect(b':');
            let value = self.parse_string();
            items.push((key, value));
            if self.consume_if(b'}') {
                return items;
            }
            self.expect(b',');
        }
    }
}

fn unescape_json(raw: &[u8]) -> String {
    let mut out = String::with_capacity(raw.len());
    let s = std::str::from_utf8(raw).expect("valid UTF-8 escaped string");
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            let ch = s[i..].chars().next().expect("valid char");
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        i += 1;
        match bytes[i] {
            b'"' => {
                out.push('"');
                i += 1;
            }
            b'\\' => {
                out.push('\\');
                i += 1;
            }
            b'/' => {
                out.push('/');
                i += 1;
            }
            b'b' => {
                out.push('\x08');
                i += 1;
            }
            b'f' => {
                out.push('\x0c');
                i += 1;
            }
            b'n' => {
                out.push('\n');
                i += 1;
            }
            b'r' => {
                out.push('\r');
                i += 1;
            }
            b't' => {
                out.push('\t');
                i += 1;
            }
            b'u' => {
                let hi = parse_hex4(&bytes[i + 1..i + 5]);
                i += 5;
                if (0xD800..=0xDBFF).contains(&hi) {
                    assert_eq!(&bytes[i..i + 2], b"\\u", "expected low surrogate");
                    let lo = parse_hex4(&bytes[i + 2..i + 6]);
                    i += 6;
                    let code =
                        0x10000 + (((u32::from(hi) - 0xD800) << 10) | (u32::from(lo) - 0xDC00));
                    out.push(char::from_u32(code).expect("valid surrogate pair"));
                } else {
                    out.push(char::from_u32(u32::from(hi)).expect("valid unicode scalar"));
                }
            }
            other => panic!("unexpected JSON escape \\{}", other as char),
        }
    }
    out
}

fn parse_hex4(bytes: &[u8]) -> u16 {
    let s = std::str::from_utf8(bytes).expect("valid hex escape");
    u16::from_str_radix(s, 16).expect("valid hex digits")
}

fn is_credential_name(name: &str) -> bool {
    ["KEY", "TOKEN", "SECRET", "PASSWORD", "CREDENTIAL", "_PAT"]
        .iter()
        .any(|part| name.contains(part))
}

struct ProviderEntry {
    id: String,
    name: String,
    env: Vec<String>,
    openrouter_policy: bool,
    headers: Vec<(String, String)>,
    models_span: (usize, usize),
    models: Vec<(String, usize, usize)>,
}

fn main() {
    println!("cargo:rerun-if-changed=assets/catalog.json");
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let catalog_path = manifest_dir.join("assets").join("catalog.json");
    let bytes = fs::read(&catalog_path).expect("read assets/catalog.json");
    let mut scanner = Scanner::new(&bytes);

    let mut providers = Vec::new();
    scanner.expect(b'{');
    if !scanner.consume_if(b'}') {
        loop {
            let id = scanner.parse_string();
            scanner.expect(b':');
            scanner.expect(b'{');
            let mut name = String::new();
            let mut env = Vec::new();
            let mut openrouter_policy = false;
            let mut headers = Vec::new();
            let mut models_span = (0, 0);
            let mut models = Vec::new();
            if !scanner.consume_if(b'}') {
                loop {
                    let field = scanner.parse_string();
                    scanner.expect(b':');
                    match field.as_str() {
                        "name" => name = scanner.parse_string(),
                        "env" => env = scanner.parse_string_array(),
                        "chat_policy" => {
                            let policy = scanner.parse_string();
                            assert_eq!(policy, "openrouter", "unexpected chat_policy {policy}");
                            openrouter_policy = true;
                        }
                        "headers" => headers = scanner.parse_string_map(),
                        "models" => {
                            scanner.skip_ws();
                            let map_start = scanner.pos;
                            scanner.expect(b'{');
                            if !scanner.consume_if(b'}') {
                                loop {
                                    let model_id = scanner.parse_string();
                                    scanner.expect(b':');
                                    let (val_start, val_end) = scanner.skip_value();
                                    models.push((model_id, val_start, val_end));
                                    if scanner.consume_if(b'}') {
                                        break;
                                    }
                                    scanner.expect(b',');
                                }
                            }
                            let map_end = scanner.pos;
                            models_span = (map_start, map_end);
                        }
                        _ => {
                            let _ = scanner.skip_value();
                        }
                    }
                    if scanner.consume_if(b'}') {
                        break;
                    }
                    scanner.expect(b',');
                }
            }
            models.sort_by(|a, b| a.0.cmp(&b.0));
            providers.push(ProviderEntry {
                id,
                name,
                env,
                openrouter_policy,
                headers,
                models_span,
                models,
            });
            if scanner.consume_if(b'}') {
                break;
            }
            scanner.expect(b',');
        }
    }
    assert!(models_loaded_ok(&providers, &bytes));
    providers.sort_by(|a, b| a.id.cmp(&b.id));

    let mut credentials = BTreeSet::new();
    for provider in &providers {
        for var in &provider.env {
            if is_credential_name(var) {
                credentials.insert(var.to_ascii_uppercase());
            }
        }
    }
    for extra in [
        "AZURE_OPENAI_API_KEY",
        "AWS_SESSION_TOKEN",
        "GOOGLE_OAUTH_ACCESS_TOKEN",
        "CLOUDFLARE_WORKERS_AI_TOKEN",
        "CF_AIG_TOKEN",
    ] {
        credentials.insert(extra.to_owned());
    }

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let out_file = out_dir.join("catalog_index.rs");
    let mut out =
        std::io::BufWriter::new(fs::File::create(out_file).expect("create catalog_index.rs"));
    writeln!(
        out,
        "pub(super) const CATALOG_BYTES: &[u8] = include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/assets/catalog.json\"));"
    )
    .unwrap();
    writeln!(
        out,
        "#[derive(Clone, Copy)]\npub(super) struct IndexedModel {{\n    pub id: &'static str,\n    pub start: usize,\n    pub end: usize,\n}}"
    )
    .unwrap();
    writeln!(
        out,
        "#[derive(Clone, Copy)]\npub(super) struct IndexedProvider {{\n    pub id: &'static str,\n    pub name: &'static str,\n    pub env: &'static [&'static str],\n    pub openrouter_policy: bool,\n    pub headers: &'static [(&'static str, &'static str)],\n    pub models_span: (usize, usize),\n    pub models: &'static [IndexedModel],\n}}"
    )
    .unwrap();

    writeln!(out, "pub(super) static PROVIDERS: &[IndexedProvider] = &[").unwrap();
    for p in &providers {
        writeln!(out, "    IndexedProvider {{").unwrap();
        writeln!(out, "        id: {:?},", p.id).unwrap();
        writeln!(out, "        name: {:?},", p.name).unwrap();
        write!(out, "        env: &[").unwrap();
        for (idx, var) in p.env.iter().enumerate() {
            if idx > 0 {
                write!(out, ", ").unwrap();
            }
            write!(out, "{var:?}").unwrap();
        }
        writeln!(out, "],").unwrap();
        writeln!(out, "        openrouter_policy: {},", p.openrouter_policy).unwrap();
        write!(out, "        headers: &[").unwrap();
        for (idx, (k, v)) in p.headers.iter().enumerate() {
            if idx > 0 {
                write!(out, ", ").unwrap();
            }
            write!(out, "({k:?}, {v:?})").unwrap();
        }
        writeln!(out, "],").unwrap();
        writeln!(
            out,
            "        models_span: ({}, {}),",
            p.models_span.0, p.models_span.1
        )
        .unwrap();
        writeln!(out, "        models: &[").unwrap();
        for (mid, start, end) in &p.models {
            writeln!(
                out,
                "            IndexedModel {{ id: {mid:?}, start: {start}, end: {end} }},"
            )
            .unwrap();
        }
        writeln!(out, "        ],").unwrap();
        writeln!(out, "    }},").unwrap();
    }
    writeln!(out, "];").unwrap();

    writeln!(out, "pub(super) static STATIC_CREDENTIALS: &[&str] = &[").unwrap();
    for cred in &credentials {
        writeln!(out, "    {cred:?},").unwrap();
    }
    writeln!(out, "];").unwrap();
    scanner.skip_ws();
    assert_eq!(scanner.pos, bytes.len(), "trailing data in catalog.json");
}

fn models_loaded_ok(providers: &[ProviderEntry], bytes: &[u8]) -> bool {
    !providers.is_empty()
        && providers
            .iter()
            .all(|p| p.models_span.1 > p.models_span.0 && bytes[p.models_span.0] == b'{')
}
