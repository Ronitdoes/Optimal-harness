use std::{env, fs, path::PathBuf};

fn main() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let desktop = env::var_os("CARGO_FEATURE_DESKTOP").is_some();

    if target_os != "windows" || target_arch != "x86_64" || !desktop {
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
    buf.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    buf.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
    buf.extend_from_slice(&0u16.to_le_bytes()); // MajorVersion
    buf.extend_from_slice(&0u16.to_le_bytes()); // MinorVersion
    buf.extend_from_slice(&0u16.to_le_bytes()); // NumberOfNamedEntries
    buf.extend_from_slice(&id_entries.to_le_bytes()); // NumberOfIdEntries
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

/// Builds a minimal x86_64 COFF object containing a `.rsrc` section with
/// `RT_ICON` entries (`1..=N`) and `RT_GROUP_ICON` (`1`) from `ico`.
fn build_rsrc_coff_x64(ico: &[u8]) -> Vec<u8> {
    let entries = parse_ico(ico);
    let n = entries.len();
    let total_data_entries = n + 1; // N RT_ICON + 1 RT_GROUP_ICON

    // Layout inside .rsrc:
    // 1. Root directory: 16 + 2 * 8 = 32 bytes (ID 3 = RT_ICON, ID 14 = RT_GROUP_ICON)
    // 2. RT_ICON level-2 directory: 16 + N * 8 bytes
    // 3. RT_GROUP_ICON level-2 directory: 16 + 1 * 8 = 24 bytes
    // 4. (N + 1) level-3 language directories: (N + 1) * (16 + 8) bytes
    // 5. (N + 1) IMAGE_RESOURCE_DATA_ENTRY structs: (N + 1) * 16 bytes
    // 6. Payloads (each 4-byte aligned): N icon blobs + 1 GRPICONDIR blob

    let root_off = 0usize;
    let icon_l2_off = root_off + 16 + 2 * 8;
    let group_l2_off = icon_l2_off + 16 + n * 8;
    let l3_start = group_l2_off + 16 + 8;
    let data_entries_start = l3_start + total_data_entries * 24;
    let payloads_start = data_entries_start + total_data_entries * 16;

    let mut rsrc = Vec::new();

    // Level 1: Root (IDs sorted ascending: 3, 14)
    push_dir_header(&mut rsrc, 2);
    push_dir_entry(&mut rsrc, 3, icon_l2_off as u32, true);
    push_dir_entry(&mut rsrc, 14, group_l2_off as u32, true);

    // Level 2: RT_ICON (IDs 1..=N)
    push_dir_header(&mut rsrc, n as u16);
    for i in 0..n {
        let l3_off = l3_start + i * 24;
        push_dir_entry(&mut rsrc, (i + 1) as u32, l3_off as u32, true);
    }

    // Level 2: RT_GROUP_ICON (ID 1)
    push_dir_header(&mut rsrc, 1);
    let group_l3_off = l3_start + n * 24;
    push_dir_entry(&mut rsrc, 1, group_l3_off as u32, true);

    // Level 3: Language 0x0409 (EN-US) for each resource
    for i in 0..total_data_entries {
        push_dir_header(&mut rsrc, 1);
        let data_entry_off = data_entries_start + i * 16;
        push_dir_entry(&mut rsrc, 0x0409, data_entry_off as u32, false);
    }

    assert_eq!(rsrc.len(), data_entries_start);

    // Reserve space for IMAGE_RESOURCE_DATA_ENTRY records, then write payloads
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

    // Write GRPICONDIR payload for RT_GROUP_ICON ID 1
    align4(&mut rsrc);
    let group_off = rsrc.len() as u32;
    rsrc.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    rsrc.extend_from_slice(&1u16.to_le_bytes()); // idType = 1 (icon)
    rsrc.extend_from_slice(&(n as u16).to_le_bytes()); // idCount
    for (i, entry) in entries.iter().enumerate() {
        rsrc.extend_from_slice(&entry.dir_bytes);
        rsrc.extend_from_slice(&((i + 1) as u16).to_le_bytes()); // nId
    }
    let group_len = (rsrc.len() as u32) - group_off;
    let group_de_off = data_entries_start + n * 16;
    rsrc[group_de_off..group_de_off + 4].copy_from_slice(&group_off.to_le_bytes());
    rsrc[group_de_off + 4..group_de_off + 8].copy_from_slice(&group_len.to_le_bytes());
    relocs.push(group_de_off as u32);

    align4(&mut rsrc);

    // Assemble COFF object
    let raw_data_ptr = 20u32 + 40u32;
    let reloc_ptr = raw_data_ptr + rsrc.len() as u32;
    let symtab_ptr = reloc_ptr + (relocs.len() as u32) * 10;

    let mut obj = Vec::with_capacity(symtab_ptr as usize + 18 + 4);

    // IMAGE_FILE_HEADER (20 bytes)
    obj.extend_from_slice(&0x8664u16.to_le_bytes()); // Machine: AMD64
    obj.extend_from_slice(&1u16.to_le_bytes()); // NumberOfSections
    obj.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
    obj.extend_from_slice(&symtab_ptr.to_le_bytes()); // PointerToSymbolTable
    obj.extend_from_slice(&1u32.to_le_bytes()); // NumberOfSymbols
    obj.extend_from_slice(&0u16.to_le_bytes()); // SizeOfOptionalHeader
    obj.extend_from_slice(&0u16.to_le_bytes()); // Characteristics

    // IMAGE_SECTION_HEADER (40 bytes)
    obj.extend_from_slice(b".rsrc\0\0\0"); // Name
    obj.extend_from_slice(&0u32.to_le_bytes()); // VirtualSize
    obj.extend_from_slice(&0u32.to_le_bytes()); // VirtualAddress
    obj.extend_from_slice(&(rsrc.len() as u32).to_le_bytes()); // SizeOfRawData
    obj.extend_from_slice(&raw_data_ptr.to_le_bytes()); // PointerToRawData
    obj.extend_from_slice(&reloc_ptr.to_le_bytes()); // PointerToRelocations
    obj.extend_from_slice(&0u32.to_le_bytes()); // PointerToLinenumbers
    obj.extend_from_slice(&(relocs.len() as u16).to_le_bytes()); // NumberOfRelocations
    obj.extend_from_slice(&0u16.to_le_bytes()); // NumberOfLinenumbers
    obj.extend_from_slice(&0x4030_0040u32.to_le_bytes()); // CNT_INITIALIZED_DATA | ALIGN_4BYTES | MEM_READ

    // Raw .rsrc section bytes
    obj.extend_from_slice(&rsrc);

    // Relocations: IMAGE_REL_AMD64_ADDR32NB (0x0003) referencing symbol 0 (.rsrc)
    for rva_off in relocs {
        obj.extend_from_slice(&rva_off.to_le_bytes()); // VirtualAddress
        obj.extend_from_slice(&0u32.to_le_bytes()); // SymbolTableIndex = 0
        obj.extend_from_slice(&0x0003u16.to_le_bytes()); // Type = IMAGE_REL_AMD64_ADDR32NB
    }

    // Symbol table: 1 static section symbol for .rsrc (18 bytes)
    obj.extend_from_slice(b".rsrc\0\0\0"); // Name
    obj.extend_from_slice(&0u32.to_le_bytes()); // Value
    obj.extend_from_slice(&1i16.to_le_bytes()); // SectionNumber = 1 (1-based)
    obj.extend_from_slice(&0u16.to_le_bytes()); // Type
    obj.push(3); // StorageClass = IMAGE_SYM_CLASS_STATIC
    obj.push(0); // NumberOfAuxSymbols

    // Empty COFF string table (4-byte length = 4)
    obj.extend_from_slice(&4u32.to_le_bytes());

    obj
}
