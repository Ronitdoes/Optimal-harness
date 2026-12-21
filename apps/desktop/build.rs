use std::{env, fs, path::PathBuf};

fn main() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    if target_os != "windows" || target_arch != "x86_64" {
        return;
    }

    let ico_path = PathBuf::from("assets/theta.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());

    let ico = fs::read(&ico_path).expect("failed to read desktop icon assets/theta.ico");
    let obj = build_rsrc_coff_x64(&ico);
    let out_path =
        PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR not set")).join("optimal-icon.o");
    fs::write(&out_path, obj).expect("failed to write compiled icon resource object");

    println!(
        "cargo:rustc-link-arg-bin=optimal-desktop={}",
        out_path.display()
    );
}

struct IconEntry {
    dir_bytes: [u8; 12],
    image_data: Vec<u8>,
}

fn parse_ico(ico: &[u8]) -> Vec<IconEntry> {
    assert!(ico.len() >= 6, "invalid ICO header");
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let kind = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    assert!(
        reserved == 0 && kind == 1 && count > 0,
        "expected non-empty ICO"
    );

    let table_end = 6 + count * 16;
    assert!(ico.len() >= table_end, "truncated ICO directory");

    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let base = 6 + i * 16;
        let size = u32::from_le_bytes(ico[base + 8..base + 12].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(ico[base + 12..base + 16].try_into().unwrap()) as usize;
        assert!(offset + size <= ico.len(), "truncated ICO image payload");
        let dir_bytes: [u8; 12] = ico[base..base + 12].try_into().unwrap();
        entries.push(IconEntry {
            dir_bytes,
            image_data: ico[offset..offset + size].to_vec(),
        });
    }
    entries
}

fn push_dir_header(buf: &mut Vec<u8>, id_entries: u16) {
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&id_entries.to_le_bytes());
}

fn push_dir_entry(buf: &mut Vec<u8>, id: u32, offset_to_data: u32, is_subdir: bool) {
    buf.extend_from_slice(&id.to_le_bytes());
    let flag = if is_subdir { 0x8000_0000 } else { 0 };
    buf.extend_from_slice(&(offset_to_data | flag).to_le_bytes());
}

fn align4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

fn build_rsrc_coff_x64(ico: &[u8]) -> Vec<u8> {
    let entries = parse_ico(ico);
    let n = entries.len();
    let total_data_entries = n + 1;

    let root_off = 0usize;
    let icon_l2_off = root_off + 16 + 2 * 8;
    let group_l2_off = icon_l2_off + 16 + n * 8;
    let l3_start = group_l2_off + 16 + 8;
    let data_entries_start = l3_start + total_data_entries * 24;
    let payloads_start = data_entries_start + total_data_entries * 16;

    let mut rsrc = Vec::new();

    push_dir_header(&mut rsrc, 2);
    push_dir_entry(&mut rsrc, 3, icon_l2_off as u32, true);
    push_dir_entry(&mut rsrc, 14, group_l2_off as u32, true);

    push_dir_header(&mut rsrc, n as u16);
    for i in 0..n {
        let l3_off = l3_start + i * 24;
        push_dir_entry(&mut rsrc, (i + 1) as u32, l3_off as u32, true);
    }

    push_dir_header(&mut rsrc, 1);
    let group_l3_off = l3_start + n * 24;
    push_dir_entry(&mut rsrc, 1, group_l3_off as u32, true);

    for i in 0..total_data_entries {
        push_dir_header(&mut rsrc, 1);
        let data_entry_off = data_entries_start + i * 16;
        push_dir_entry(&mut rsrc, 0x0409, data_entry_off as u32, false);
    }

    assert_eq!(rsrc.len(), data_entries_start);

    rsrc.resize(payloads_start, 0);

    let mut relocs = Vec::with_capacity(total_data_entries);
    for (i, entry) in entries.iter().enumerate() {
        align4(&mut rsrc);
        let payload_off = rsrc.len() as u32;
        let payload_len = entry.image_data.len() as u32;
        rsrc.extend_from_slice(&entry.image_data);

        let de_off = data_entries_start + i * 16;
        rsrc[de_off..de_off + 4].copy_from_slice(&payload_off.to_le_bytes());
        rsrc[de_off + 4..de_off + 8].copy_from_slice(&payload_len.to_le_bytes());
        relocs.push(de_off as u32);
    }

    align4(&mut rsrc);
    let group_off = rsrc.len() as u32;
    rsrc.extend_from_slice(&0u16.to_le_bytes());
    rsrc.extend_from_slice(&1u16.to_le_bytes());
    rsrc.extend_from_slice(&(n as u16).to_le_bytes());
    for (i, entry) in entries.iter().enumerate() {
        rsrc.extend_from_slice(&entry.dir_bytes);
        rsrc.extend_from_slice(&((i + 1) as u16).to_le_bytes());
    }
    let group_len = (rsrc.len() as u32) - group_off;
    let group_de_off = data_entries_start + n * 16;
    rsrc[group_de_off..group_de_off + 4].copy_from_slice(&group_off.to_le_bytes());
    rsrc[group_de_off + 4..group_de_off + 8].copy_from_slice(&group_len.to_le_bytes());
    relocs.push(group_de_off as u32);

    align4(&mut rsrc);

    let raw_data_ptr = 20u32 + 40u32;
    let reloc_ptr = raw_data_ptr + rsrc.len() as u32;
    let symtab_ptr = reloc_ptr + (relocs.len() as u32) * 10;

    let mut obj = Vec::with_capacity(symtab_ptr as usize + 18 + 4);

    obj.extend_from_slice(&0x8664u16.to_le_bytes());
    obj.extend_from_slice(&1u16.to_le_bytes());
    obj.extend_from_slice(&0u32.to_le_bytes());
    obj.extend_from_slice(&symtab_ptr.to_le_bytes());
    obj.extend_from_slice(&1u32.to_le_bytes());
    obj.extend_from_slice(&0u16.to_le_bytes());
    obj.extend_from_slice(&0u16.to_le_bytes());

    obj.extend_from_slice(b".rsrc\0\0\0");
    obj.extend_from_slice(&0u32.to_le_bytes());
    obj.extend_from_slice(&0u32.to_le_bytes());
    obj.extend_from_slice(&(rsrc.len() as u32).to_le_bytes());
    obj.extend_from_slice(&raw_data_ptr.to_le_bytes());
    obj.extend_from_slice(&reloc_ptr.to_le_bytes());
    obj.extend_from_slice(&0u32.to_le_bytes());
    obj.extend_from_slice(&(relocs.len() as u16).to_le_bytes());
    obj.extend_from_slice(&0u16.to_le_bytes());
    obj.extend_from_slice(&0x4030_0040u32.to_le_bytes());

    obj.extend_from_slice(&rsrc);

    for rva_off in relocs {
        obj.extend_from_slice(&rva_off.to_le_bytes());
        obj.extend_from_slice(&0u32.to_le_bytes());
        obj.extend_from_slice(&0x0003u16.to_le_bytes());
    }

    obj.extend_from_slice(b".rsrc\0\0\0");
    obj.extend_from_slice(&0u32.to_le_bytes());
    obj.extend_from_slice(&1i16.to_le_bytes());
    obj.extend_from_slice(&0u16.to_le_bytes());
    obj.push(3);
    obj.push(0);

    obj.extend_from_slice(&4u32.to_le_bytes());

    obj
}
