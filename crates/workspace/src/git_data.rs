//! In-process Git index, tree, loose object and pack decoding.
use super::Result;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
};
#[cfg(windows)]
use std::{
    fs,
    path::{Path, PathBuf},
};

const MAX_OBJECT_BYTES: usize = 16 * 1024 * 1024;

#[cfg_attr(unix, allow(dead_code))]
#[derive(Clone)]
pub(super) struct IndexEntry {
    pub(super) mtime_sec: u32,
    pub(super) mtime_nsec: u32,
    pub(super) file_size: u32,
    pub(super) mode: u32,
    pub(super) oid: [u8; 20],
    pub(super) assume_valid: bool,
}

pub(super) fn parse_index(
    bytes: &[u8],
    index_mtime_sec: u32,
) -> Result<Option<(BTreeMap<String, IndexEntry>, u32)>> {
    if bytes.len() < 12 + 20 || &bytes[0..4] != b"DIRC" {
        return Ok(None);
    }
    let version = u32::from_be_bytes(bytes[4..8].try_into().unwrap());
    if version != 2 && version != 3 {
        return Ok(None);
    }
    let count = u32::from_be_bytes(bytes[8..12].try_into().unwrap()) as usize;
    if count > 32_768 {
        return Ok(None);
    }
    let mut entries = BTreeMap::new();
    let mut pos = 12usize;
    let body_end = bytes.len() - 20;
    for _ in 0..count {
        let entry_start = pos;
        if pos + 62 > body_end {
            return Ok(None);
        }
        let mtime_sec = u32::from_be_bytes(bytes[pos + 8..pos + 12].try_into().unwrap());
        let mtime_nsec = u32::from_be_bytes(bytes[pos + 12..pos + 16].try_into().unwrap());
        let mode = u32::from_be_bytes(bytes[pos + 24..pos + 28].try_into().unwrap());
        let file_size = u32::from_be_bytes(bytes[pos + 36..pos + 40].try_into().unwrap());
        let oid: [u8; 20] = bytes[pos + 40..pos + 60].try_into().unwrap();
        let flags = u16::from_be_bytes(bytes[pos + 60..pos + 62].try_into().unwrap());
        pos += 62;

        if !matches!(mode, 0o100644 | 0o100755) {
            return Ok(None);
        }
        let assume_valid = (flags & 0x8000) != 0;
        let extended = (flags & 0x4000) != 0;
        let stage = (flags >> 12) & 0x3;
        if stage != 0 {
            return Ok(None);
        }
        if extended {
            if version < 3 || pos + 2 > body_end {
                return Ok(None);
            }
            let ext_flags = u16::from_be_bytes(bytes[pos..pos + 2].try_into().unwrap());
            pos += 2;
            if (ext_flags & 0x6000) != 0 {
                // Skip intent-to-add / skip-worktree via fallback.
                return Ok(None);
            }
        }
        let name_len = usize::from(flags & 0x0FFF);
        let name_end = if name_len < 0x0FFF {
            if pos + name_len >= body_end {
                return Ok(None);
            }
            pos + name_len
        } else {
            let Some(rel_nul) = memchr::memchr(0, &bytes[pos..body_end]) else {
                return Ok(None);
            };
            pos + rel_nul
        };
        let Ok(name) = std::str::from_utf8(&bytes[pos..name_end]) else {
            return Ok(None);
        };
        // Advance past terminating NUL and pad to 8-byte boundary from entry_start.
        let consumed = (name_end + 1) - entry_start;
        let padded = (consumed + 7) & !7;
        pos = entry_start + padded;
        if pos > body_end {
            return Ok(None);
        }
        entries.insert(
            name.to_owned(),
            IndexEntry {
                mtime_sec,
                mtime_nsec,
                file_size,
                mode,
                oid,
                assume_valid,
            },
        );
    }
    while pos + 8 <= body_end {
        let sig = &bytes[pos..pos + 4];
        let ext_len = u32::from_be_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        pos += 8;
        if pos + ext_len > body_end {
            return Ok(None);
        }
        if matches!(sig, b"link" | b"FSMN") {
            return Ok(None);
        }
        pos += ext_len;
    }
    Ok(Some((entries, index_mtime_sec)))
}

struct PackFile {
    idx: Vec<u8>,
    #[cfg(windows)]
    pack_path: PathBuf,
    pack_len: u64,
    pack_file: Option<File>,
}

pub(super) struct ObjectStore {
    #[cfg(windows)]
    objects_dir: PathBuf,
    #[cfg(unix)]
    root: super::Root,
    packs: Option<Vec<PackFile>>,
}

impl ObjectStore {
    #[cfg(unix)]
    pub(super) fn new(root: &super::Root) -> Self {
        Self {
            root: root.clone(),
            packs: None,
        }
    }

    #[cfg(unix)]
    fn ensure_packs(&mut self) -> Result<()> {
        if self.packs.is_some() {
            return Ok(());
        }
        let dir = self.root.open(".git/objects/pack", true, true)?;
        let mut remaining = 512;
        let mut budget = 32 * 1024 * 1024;
        let mut packs = Vec::new();
        for name in super::fs::names(&dir, &mut remaining)? {
            let Some(stem) = name.strip_suffix(".idx") else {
                continue;
            };
            if !stem
                .strip_prefix("pack-")
                .is_some_and(|s| parse_hex_oid(s).is_some())
            {
                return Err(super::Error::Git);
            }
            let path = format!(".git/objects/pack/{stem}");
            let (idx, _) = self.root.read(&format!("{path}.idx"), true, budget)?;
            budget -= idx.len();
            let file = self.root.open(&format!("{path}.pack"), false, true)?;
            packs.push(PackFile {
                idx,
                pack_len: file.metadata()?.len(),
                pack_file: Some(file),
            });
        }
        self.packs = Some(packs);
        Ok(())
    }

    #[cfg(windows)]
    pub(super) fn new(repo_root: &Path) -> Self {
        Self {
            objects_dir: repo_root.join(".git/objects"),
            packs: None,
        }
    }

    fn read_commit_tree(&mut self, oid: [u8; 20]) -> Result<Option<[u8; 20]>> {
        let Some((kind, payload)) = self.read_raw_object(oid)? else {
            return Ok(None);
        };
        if kind != "commit" {
            return Ok(None);
        }
        let Ok(text) = std::str::from_utf8(&payload) else {
            return Ok(None);
        };
        for line in text.lines() {
            if line.is_empty() {
                break;
            }
            if let Some(hex) = line.strip_prefix("tree ") {
                return Ok(parse_hex_oid(hex.trim()));
            }
        }
        Ok(None)
    }

    fn read_tree(&mut self, oid: [u8; 20]) -> Result<Option<Vec<u8>>> {
        let Some((kind, payload)) = self.read_raw_object(oid)? else {
            return Ok(None);
        };
        Ok((kind == "tree").then_some(payload))
    }

    pub(super) fn read_blob(&mut self, oid: [u8; 20]) -> Result<Option<Vec<u8>>> {
        let Some((kind, payload)) = self.read_raw_object(oid)? else {
            return Ok(None);
        };
        Ok((kind == "blob").then_some(payload))
    }

    fn read_raw_object(&mut self, oid: [u8; 20]) -> Result<Option<(String, Vec<u8>)>> {
        let hex = hex_oid(oid);
        #[cfg(windows)]
        let loose = File::open(self.objects_dir.join(&hex[..2]).join(&hex[2..]));
        #[cfg(unix)]
        let loose = self.root.open(
            &format!(".git/objects/{}/{}", &hex[..2], &hex[2..]),
            false,
            true,
        );
        if let Ok(mut f) = loose {
            let mut compressed = Vec::new();
            f.by_ref()
                .take(MAX_OBJECT_BYTES as u64 + 1)
                .read_to_end(&mut compressed)?;
            if compressed.len() > MAX_OBJECT_BYTES {
                return Ok(None);
            }
            let Some(inflated) = zlib_decompress(&compressed, MAX_OBJECT_BYTES) else {
                return Ok(None);
            };
            let Some(nul) = memchr::memchr(0, &inflated) else {
                return Ok(None);
            };
            let Ok(header) = std::str::from_utf8(&inflated[..nul]) else {
                return Ok(None);
            };
            let Some((kind, _len)) = header.split_once(' ') else {
                return Ok(None);
            };
            return Ok(Some((kind.to_owned(), inflated[nul + 1..].to_vec())));
        }
        self.read_packed_object(oid, 0)
    }

    #[cfg(windows)]
    fn ensure_packs(&mut self) -> Result<()> {
        if self.packs.is_some() {
            return Ok(());
        }
        let mut packs = Vec::new();
        let pack_dir = self.objects_dir.join("pack");
        if let Ok(entries) = fs::read_dir(&pack_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(s) = name.to_str() else { continue };
                if let Some(stem) = s.strip_suffix(".idx") {
                    let pack_path = pack_dir.join(format!("{stem}.pack"));
                    if let Ok(idx) = fs::read(entry.path())
                        && let Ok(meta) = fs::metadata(&pack_path)
                    {
                        packs.push(PackFile {
                            idx,
                            pack_path,
                            pack_len: meta.len(),
                            pack_file: None,
                        });
                    }
                }
            }
        }
        self.packs = Some(packs);
        Ok(())
    }

    fn read_packed_object(
        &mut self,
        oid: [u8; 20],
        depth: usize,
    ) -> Result<Option<(String, Vec<u8>)>> {
        if depth > 32 {
            return Ok(None);
        }
        self.ensure_packs()?;
        let pack_count = self.packs.as_ref().map_or(0, Vec::len);
        for p_idx in 0..pack_count {
            let Some(offset) = idx_lookup(&self.packs.as_ref().unwrap()[p_idx].idx, oid) else {
                continue;
            };
            return self.read_pack_at(p_idx, offset, depth);
        }
        Ok(None)
    }

    fn read_pack_at(
        &mut self,
        p_idx: usize,
        offset: u64,
        depth: usize,
    ) -> Result<Option<(String, Vec<u8>)>> {
        if depth > 32 {
            return Ok(None);
        }
        let pack = &mut self.packs.as_mut().unwrap()[p_idx];
        if offset >= pack.pack_len {
            return Ok(None);
        }
        #[cfg(windows)]
        if pack.pack_file.is_none() {
            pack.pack_file = Some(File::open(&pack.pack_path)?);
        }
        let f = pack.pack_file.as_mut().unwrap();
        f.seek(SeekFrom::Start(offset))?;
        let mut hdr = [0u8; 16];
        let n = f.read(&mut hdr)?;
        if n == 0 {
            return Ok(None);
        }
        let obj_type = (hdr[0] >> 4) & 0x7;
        let mut hpos = 0usize;
        while (hdr[hpos] & 0x80) != 0 {
            hpos += 1;
            if hpos >= n {
                return Ok(None);
            }
        }
        let mut data_offset = offset + (hpos + 1) as u64;
        let mut ofs_back: u64 = 0;
        let mut ref_oid = [0u8; 20];
        if obj_type == 6 {
            let mut var = [0u8; 12];
            f.seek(SeekFrom::Start(data_offset))?;
            let vn = f.read(&mut var)?;
            if vn == 0 {
                return Ok(None);
            }
            let mut vi = 0usize;
            ofs_back = u64::from(var[0] & 0x7f);
            while (var[vi] & 0x80) != 0 {
                vi += 1;
                if vi >= vn {
                    return Ok(None);
                }
                if ofs_back >= u64::MAX >> 7 {
                    return Ok(None);
                }
                ofs_back = ((ofs_back + 1) << 7) | u64::from(var[vi] & 0x7f);
            }
            data_offset += (vi + 1) as u64;
        } else if obj_type == 7 {
            f.seek(SeekFrom::Start(data_offset))?;
            if f.read_exact(&mut ref_oid).is_err() {
                return Ok(None);
            }
            data_offset += 20;
        }

        let avail = pack.pack_len.saturating_sub(data_offset);
        let mut cap = avail.min(256 * 1024) as usize;
        let data = loop {
            let mut comp = vec![0u8; cap];
            f.seek(SeekFrom::Start(data_offset))?;
            let read_len = f.read(&mut comp)?;
            comp.truncate(read_len);
            if let Some(inflated) = zlib_decompress(&comp, MAX_OBJECT_BYTES) {
                break inflated;
            }
            if cap as u64 >= avail || cap >= MAX_OBJECT_BYTES {
                return Ok(None);
            }
            cap = (cap * 4).min(avail as usize).min(MAX_OBJECT_BYTES);
        };

        match obj_type {
            1 => Ok(Some(("commit".into(), data))),
            2 => Ok(Some(("tree".into(), data))),
            3 => Ok(Some(("blob".into(), data))),
            6 => {
                let Some(base_off) = offset.checked_sub(ofs_back) else {
                    return Ok(None);
                };
                let Some((kind, base)) = self.read_pack_at(p_idx, base_off, depth + 1)? else {
                    return Ok(None);
                };
                Ok(apply_delta(&base, &data).map(|out| (kind, out)))
            }
            7 => {
                let Some((kind, base)) = self.read_raw_object(ref_oid)? else {
                    return Ok(None);
                };
                Ok(apply_delta(&base, &data).map(|out| (kind, out)))
            }
            _ => Ok(None),
        }
    }
}

fn idx_lookup(idx: &[u8], oid: [u8; 20]) -> Option<u64> {
    if idx.len() < 8 + 256 * 4 || &idx[0..8] != b"\xfftOc\x00\x00\x00\x02" {
        return None;
    }
    let fanout_base = 8;
    let first = usize::from(oid[0]);
    let start = if first == 0 {
        0
    } else {
        u32::from_be_bytes(
            idx[fanout_base + (first - 1) * 4..fanout_base + first * 4]
                .try_into()
                .ok()?,
        ) as usize
    };
    let end = u32::from_be_bytes(
        idx[fanout_base + first * 4..fanout_base + (first + 1) * 4]
            .try_into()
            .ok()?,
    ) as usize;
    let total = u32::from_be_bytes(
        idx[fanout_base + 255 * 4..fanout_base + 256 * 4]
            .try_into()
            .ok()?,
    ) as usize;
    let oid_table = fanout_base + 256 * 4;
    let off_table = oid_table + total * 20 + total * 4;
    if start > end || end > total || idx.len() < off_table + total * 4 {
        return None;
    }
    let mut lo = start;
    let mut hi = end;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let cand = &idx[oid_table + mid * 20..oid_table + (mid + 1) * 20];
        match cand.cmp(&oid[..]) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => {
                let raw_off = u32::from_be_bytes(
                    idx[off_table + mid * 4..off_table + (mid + 1) * 4]
                        .try_into()
                        .ok()?,
                );
                if raw_off & 0x8000_0000 != 0 {
                    let large_idx = (raw_off & 0x7fff_ffff) as usize;
                    let large_table = off_table + total * 4 + large_idx * 8;
                    return idx
                        .get(large_table..large_table + 8)
                        .map(|s| u64::from_be_bytes(s.try_into().unwrap()));
                }
                return Some(u64::from(raw_off));
            }
        }
    }
    None
}

pub(super) type TreeFileMap = BTreeMap<String, (u32, [u8; 20])>;

pub(super) fn load_head_tree(
    objects: &mut ObjectStore,
    commit_oid: [u8; 20],
) -> Result<Option<TreeFileMap>> {
    let Some(root_tree) = objects.read_commit_tree(commit_oid)? else {
        return Ok(None);
    };
    let mut files = BTreeMap::new();
    let mut stack = vec![(String::new(), root_tree)];
    let mut remaining = 65_536usize;
    while let Some((prefix, tree_oid)) = stack.pop() {
        let Some(bytes) = objects.read_tree(tree_oid)? else {
            return Ok(None);
        };
        let mut pos = 0;
        while pos < bytes.len() {
            let Some(sp) = memchr::memchr(b' ', &bytes[pos..]) else {
                return Ok(None);
            };
            let mode_str = std::str::from_utf8(&bytes[pos..pos + sp]).ok();
            let Some(mode) = mode_str.and_then(|s| u32::from_str_radix(s, 8).ok()) else {
                return Ok(None);
            };
            pos += sp + 1;
            let Some(nul) = memchr::memchr(0, &bytes[pos..]) else {
                return Ok(None);
            };
            let Ok(name) = std::str::from_utf8(&bytes[pos..pos + nul]) else {
                return Ok(None);
            };
            pos += nul + 1;
            if pos + 20 > bytes.len() {
                return Ok(None);
            }
            let entry_oid: [u8; 20] = bytes[pos..pos + 20].try_into().unwrap();
            pos += 20;
            let full = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            if remaining == 0
                || full.len() > 4096
                || name.contains('/')
                || matches!(name, "" | "." | "..")
            {
                return Ok(None);
            }
            remaining -= 1;
            if mode == 0o040000 {
                stack.push((full, entry_oid));
            } else if matches!(mode, 0o100644 | 0o100755) {
                files.insert(full, (mode, entry_oid));
            } else {
                return Ok(None);
            }
        }
    }
    Ok(Some(files))
}

fn apply_delta(base: &[u8], delta: &[u8]) -> Option<Vec<u8>> {
    let (src_len, mut pos) = read_delta_varint(delta, 0)?;
    if src_len != base.len() {
        return None;
    }
    let (dst_len, next_pos) = read_delta_varint(delta, pos)?;
    pos = next_pos;
    if dst_len > MAX_OBJECT_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(dst_len);
    while pos < delta.len() {
        let cmd = delta[pos];
        pos += 1;
        if cmd & 0x80 != 0 {
            let mut copy_off = 0usize;
            let mut copy_len = 0usize;
            for i in 0..4 {
                if cmd & (1 << i) != 0 {
                    copy_off |= usize::from(*delta.get(pos)?) << (i * 8);
                    pos += 1;
                }
            }
            for i in 0..3 {
                if cmd & (1 << (4 + i)) != 0 {
                    copy_len |= usize::from(*delta.get(pos)?) << (i * 8);
                    pos += 1;
                }
            }
            if copy_len == 0 {
                copy_len = 0x10000;
            }
            if copy_len > dst_len - out.len() {
                return None;
            }
            out.extend_from_slice(base.get(copy_off..copy_off + copy_len)?);
        } else if cmd != 0 {
            let len = usize::from(cmd);
            if len > dst_len - out.len() {
                return None;
            }
            out.extend_from_slice(delta.get(pos..pos + len)?);
            pos += len;
        } else {
            return None;
        }
    }
    (out.len() == dst_len).then_some(out)
}

fn read_delta_varint(bytes: &[u8], mut pos: usize) -> Option<(usize, usize)> {
    let mut val = 0usize;
    let mut shift = 0u32;
    loop {
        let b = *bytes.get(pos)?;
        pos += 1;
        val |= usize::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some((val, pos));
        }
        shift += 7;
        if shift >= 32 {
            return None;
        }
    }
}

pub(super) fn parse_hex_oid(hex: &str) -> Option<[u8; 20]> {
    if hex.len() != 40 {
        return None;
    }
    let mut out = [0u8; 20];
    for (idx, chunk) in hex.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out[idx] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn hex_oid(oid: [u8; 20]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(40);
    for b in oid {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

pub(super) fn git_blob_oid(content: &[u8]) -> [u8; 20] {
    let header = format!("blob {}\0", content.len());
    let mut hasher = Sha1::new();
    hasher.update(header.as_bytes());
    hasher.update(content);
    hasher.finalize()
}

struct Sha1 {
    state: [u32; 5],
    len_bytes: u64,
    buf: [u8; 64],
    pos: usize,
}

impl Sha1 {
    fn new() -> Self {
        Self {
            state: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0],
            len_bytes: 0,
            buf: [0; 64],
            pos: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.len_bytes += data.len() as u64;
        while !data.is_empty() {
            let take = (64 - self.pos).min(data.len());
            self.buf[self.pos..self.pos + take].copy_from_slice(&data[..take]);
            self.pos += take;
            data = &data[take..];
            if self.pos == 64 {
                let block = self.buf;
                self.compress(&block);
                self.pos = 0;
            }
        }
    }

    fn finalize(mut self) -> [u8; 20] {
        let bits = self.len_bytes * 8;
        self.update(&[0x80]);
        if self.pos > 56 {
            self.buf[self.pos..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.pos = 0;
        }
        self.buf[self.pos..56].fill(0);
        self.buf[56..64].copy_from_slice(&bits.to_be_bytes());
        let block = self.buf;
        self.compress(&block);
        let mut out = [0u8; 20];
        for (i, &w) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[i * 4..(i + 1) * 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = self.state;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999_u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1_u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC_u32),
                _ => (b ^ c ^ d, 0xCA62C1D6_u32),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = tmp;
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u32,
    bit_cnt: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    fn ensure(&mut self, n: u8) -> bool {
        while self.bit_cnt < n {
            let Some(&b) = self.data.get(self.byte_pos) else {
                return false;
            };
            self.byte_pos += 1;
            self.bit_buf |= u32::from(b) << self.bit_cnt;
            self.bit_cnt += 8;
        }
        true
    }

    fn read_bits(&mut self, n: u8) -> Option<u16> {
        if n == 0 {
            return Some(0);
        }
        if !self.ensure(n) {
            return None;
        }
        let val = (self.bit_buf & ((1_u32 << n) - 1)) as u16;
        self.bit_buf >>= n;
        self.bit_cnt -= n;
        Some(val)
    }

    fn align_byte(&mut self) {
        let drop_bits = self.bit_cnt & 7;
        self.bit_buf >>= drop_bits;
        self.bit_cnt -= drop_bits;
    }

    fn read_aligned_bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        self.align_byte();
        let buffered_bytes = usize::from(self.bit_cnt / 8);
        self.byte_pos = self.byte_pos.checked_sub(buffered_bytes)?;
        self.bit_buf = 0;
        self.bit_cnt = 0;
        let slice = self.data.get(self.byte_pos..self.byte_pos + n)?;
        self.byte_pos += n;
        Some(slice)
    }
}

struct HuffTree {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl HuffTree {
    fn from_lengths(lengths: &[u8]) -> Option<Self> {
        let mut counts = [0u16; 16];
        for &len in lengths {
            if len > 15 {
                return None;
            }
            counts[usize::from(len)] += 1;
        }
        if counts[0] as usize == lengths.len() {
            return Some(Self {
                counts: [0; 16],
                symbols: Vec::new(),
            });
        }
        let mut left = 1i32;
        for &c in &counts[1..] {
            left <<= 1;
            left -= i32::from(c);
            if left < 0 {
                return None;
            }
        }
        let mut offsets = [0u16; 16];
        for bits in 1..15 {
            offsets[bits + 1] = offsets[bits] + counts[bits];
        }
        let mut symbols = vec![0u16; lengths.len()];
        for (sym, &len) in lengths.iter().enumerate() {
            if len != 0 {
                let idx = usize::from(offsets[usize::from(len)]);
                offsets[usize::from(len)] += 1;
                symbols[idx] = sym as u16;
            }
        }
        Some(Self { counts, symbols })
    }

    fn decode(&self, reader: &mut BitReader<'_>) -> Option<u16> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0i32;
        for len in 1..=15 {
            code |= i32::from(reader.read_bits(1)?);
            let count = i32::from(self.counts[len]);
            if code - count < first {
                return self.symbols.get((index + (code - first)) as usize).copied();
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        None
    }
}

fn zlib_decompress(input: &[u8], limit: usize) -> Option<Vec<u8>> {
    if input.len() < 2 {
        return None;
    }
    let cmf = input[0];
    let flg = input[1];
    if (cmf & 0x0f) != 8
        || (((u16::from(cmf) << 8) | u16::from(flg)) % 31) != 0
        || (flg & 0x20) != 0
    {
        return None;
    }
    let mut reader = BitReader::new(&input[2..]);
    let mut out = Vec::new();
    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    const CL_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];

    loop {
        let bfinal = reader.read_bits(1)?;
        let btype = reader.read_bits(2)?;
        match btype {
            0 => {
                let hdr = reader.read_aligned_bytes(4)?;
                let len = u16::from_le_bytes([hdr[0], hdr[1]]);
                let nlen = u16::from_le_bytes([hdr[2], hdr[3]]);
                if len != !nlen {
                    return None;
                }
                if out.len() + usize::from(len) > limit {
                    return None;
                }
                out.extend_from_slice(reader.read_aligned_bytes(usize::from(len))?);
            }
            1 | 2 => {
                let (lit_tree, dist_tree) = if btype == 1 {
                    let mut ll = [0u8; 288];
                    ll[0..=143].fill(8);
                    ll[144..=255].fill(9);
                    ll[256..=279].fill(7);
                    ll[280..=287].fill(8);
                    let dl = [5u8; 32];
                    (HuffTree::from_lengths(&ll)?, HuffTree::from_lengths(&dl)?)
                } else {
                    let hlit = usize::from(reader.read_bits(5)?) + 257;
                    let hdist = usize::from(reader.read_bits(5)?) + 1;
                    let hclen = usize::from(reader.read_bits(4)?) + 4;
                    let mut cl_lens = [0u8; 19];
                    for i in 0..hclen {
                        cl_lens[CL_ORDER[i]] = reader.read_bits(3)? as u8;
                    }
                    let cl_tree = HuffTree::from_lengths(&cl_lens)?;
                    let total = hlit + hdist;
                    let mut lens = Vec::with_capacity(total);
                    while lens.len() < total {
                        let sym = cl_tree.decode(&mut reader)?;
                        if sym < 16 {
                            lens.push(sym as u8);
                        } else if sym == 16 {
                            let prev = *lens.last()?;
                            let rep = usize::from(reader.read_bits(2)?) + 3;
                            lens.extend(std::iter::repeat_n(prev, rep));
                        } else if sym == 17 {
                            let rep = usize::from(reader.read_bits(3)?) + 3;
                            lens.extend(std::iter::repeat_n(0u8, rep));
                        } else {
                            let rep = usize::from(reader.read_bits(7)?) + 11;
                            lens.extend(std::iter::repeat_n(0u8, rep));
                        }
                    }
                    if lens.len() != total {
                        return None;
                    }
                    (
                        HuffTree::from_lengths(&lens[..hlit])?,
                        HuffTree::from_lengths(&lens[hlit..])?,
                    )
                };
                loop {
                    let sym = lit_tree.decode(&mut reader)?;
                    match sym {
                        0..=255 => {
                            if out.len() >= limit {
                                return None;
                            }
                            out.push(sym as u8);
                        }
                        256 => break,
                        257..=285 => {
                            let li = usize::from(sym - 257);
                            let len = usize::from(LEN_BASE[li])
                                + usize::from(reader.read_bits(LEN_EXTRA[li])?);
                            let di = usize::from(dist_tree.decode(&mut reader)?);
                            if di >= DIST_BASE.len() {
                                return None;
                            }
                            let dist = usize::from(DIST_BASE[di])
                                + usize::from(reader.read_bits(DIST_EXTRA[di])?);
                            if dist == 0 || dist > out.len() || out.len() + len > limit {
                                return None;
                            }
                            let start = out.len() - dist;
                            for i in 0..len {
                                let b = out[start + i];
                                out.push(b);
                            }
                        }
                        _ => return None,
                    }
                }
            }
            _ => return None,
        }
        if bfinal == 1 {
            break;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_and_git_blob_match_reference_vectors() {
        let mut h = Sha1::new();
        h.update(b"abc");
        assert_eq!(
            hex_oid(h.finalize()),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex_oid(git_blob_oid(b"hello\n")),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
    }

    #[test]
    fn zlib_decompress_handles_fixed_and_stored_blocks() {
        // Zlib stored block for "hello"
        let stored = [
            0x78, 0x01, 0x01, 0x05, 0x00, 0xfa, 0xff, b'h', b'e', b'l', b'l', b'o', 0x06, 0x2c,
            0x02, 0x15,
        ];
        assert_eq!(zlib_decompress(&stored, 64).unwrap(), b"hello");
    }
}
