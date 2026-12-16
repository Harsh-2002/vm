//! Minimal ISO 9660 + Rock Ridge writer for cloud-init NoCloud seed images.
//!
//! Only what cloud-init needs: a volume labelled `cidata` containing small
//! files (`user-data`, `meta-data`, optional `network-config`) with Rock Ridge
//! names so Linux mounts them verbatim. No external `genisoimage`/`xorriso`.

use crate::error::{Error, Result};

const SECTOR: usize = 2048;
const PVD_LBA: usize = 16;
const TERMINATOR_LBA: usize = 17;
const L_PATH_LBA: usize = 18;
const M_PATH_LBA: usize = 19;
const ROOT_DIR_LBA: usize = 20;
const DATA_START_LBA: usize = 21;

const FLAG_DIR: u8 = 0x02;

/// Build a NoCloud seed ISO from `(name, bytes)` pairs.
///
/// Names must be simple file names (no `/`), and the whole set must fit in the
/// single root directory sector this minimal writer emits.
pub fn build_iso(files: &[(&str, &[u8])]) -> Result<Vec<u8>> {
    if files.is_empty() {
        return Err(Error::User("cannot build an empty ISO image".into()));
    }
    for (name, _) in files {
        if name.is_empty() || name.contains('/') || !name.is_ascii() {
            return Err(Error::User(format!("invalid ISO file name: {name:?}")));
        }
    }

    // Assign file data sectors.
    let mut next_lba = DATA_START_LBA as u32;
    let mut placed: Vec<PlacedFile<'_>> = Vec::with_capacity(files.len());
    for (name, bytes) in files {
        let sectors = (bytes.len().div_ceil(SECTOR)).max(1) as u32;
        placed.push(PlacedFile {
            name,
            bytes,
            lba: next_lba,
        });
        next_lba = next_lba
            .checked_add(sectors)
            .ok_or_else(|| Error::User("ISO image too large".into()))?;
    }
    let total_sectors = next_lba;
    let mut image = vec![0u8; total_sectors as usize * SECTOR];

    write_pvd(&mut image, total_sectors, ROOT_DIR_LBA as u32)?;
    write_terminator(&mut image);
    write_path_tables(&mut image);
    write_root_directory(&mut image, &placed)?;
    for file in &placed {
        let off = file.lba as usize * SECTOR;
        image[off..off + file.bytes.len()].copy_from_slice(file.bytes);
    }
    Ok(image)
}

struct PlacedFile<'a> {
    name: &'a str,
    bytes: &'a [u8],
    lba: u32,
}

fn write_pvd(image: &mut [u8], total_sectors: u32, root_lba: u32) -> Result<()> {
    let off = PVD_LBA * SECTOR;
    let pvd = &mut image[off..off + SECTOR];
    pvd[0] = 1;
    pvd[1..6].copy_from_slice(b"CD001");
    pvd[6] = 1;
    write_padded(pvd, 8, 32, b"LINUX");
    write_padded(pvd, 40, 32, b"cidata");
    put_both32(pvd, 80, total_sectors);
    put_both16(pvd, 120, 1);
    put_both16(pvd, 124, 1);
    put_both16(pvd, 128, SECTOR as u16);
    put_both32(pvd, 132, 10);
    pvd[140..144].copy_from_slice(&(L_PATH_LBA as u32).to_le_bytes());
    pvd[148..152].copy_from_slice(&(M_PATH_LBA as u32).to_be_bytes());

    let root = dir_record(b"\x00", root_lba, SECTOR as u32, FLAG_DIR, &[])?;
    if root.len() != 34 {
        return Err(Error::User(format!(
            "internal ISO error: PVD root record is {} bytes",
            root.len()
        )));
    }
    pvd[156..190].copy_from_slice(&root);

    write_padded(pvd, 190, 128, b"");
    write_padded(pvd, 318, 128, b"");
    write_padded(pvd, 446, 128, b"");
    write_padded(pvd, 574, 128, b"VM SEED");
    write_padded(pvd, 702, 37, b"");
    write_padded(pvd, 739, 37, b"");
    write_padded(pvd, 776, 37, b"");
    let date = volume_date();
    pvd[813..830].copy_from_slice(&date);
    pvd[830..847].copy_from_slice(&date);
    pvd[847..864].copy_from_slice(&zero_date());
    pvd[864..881].copy_from_slice(&zero_date());
    pvd[881] = 1;
    Ok(())
}

fn write_terminator(image: &mut [u8]) {
    let off = TERMINATOR_LBA * SECTOR;
    let b = &mut image[off..off + SECTOR];
    b[0] = 255;
    b[1..6].copy_from_slice(b"CD001");
    b[6] = 1;
}

fn write_path_tables(image: &mut [u8]) {
    let root_lba = ROOT_DIR_LBA as u32;
    let mut l = vec![1u8, 0];
    l.extend_from_slice(&root_lba.to_le_bytes());
    l.extend_from_slice(&1u16.to_le_bytes());
    l.push(0);
    l.push(0);
    let off_l = L_PATH_LBA * SECTOR;
    image[off_l..off_l + l.len()].copy_from_slice(&l);

    let mut m = vec![1u8, 0];
    m.extend_from_slice(&root_lba.to_be_bytes());
    m.extend_from_slice(&1u16.to_be_bytes());
    m.push(0);
    m.push(0);
    let off_m = M_PATH_LBA * SECTOR;
    image[off_m..off_m + m.len()].copy_from_slice(&m);
}

fn write_root_directory(image: &mut [u8], files: &[PlacedFile<'_>]) -> Result<()> {
    let root_lba = ROOT_DIR_LBA as u32;
    let date = record_date();

    let mut system_use_dot = Vec::new();
    system_use_dot.extend_from_slice(&susp_sp());
    system_use_dot.extend_from_slice(&susp_rr(0x81));
    system_use_dot.extend_from_slice(&susp_px(true));
    system_use_dot.extend_from_slice(&susp_tf(date));

    let mut dir = Vec::new();
    dir.extend_from_slice(&dir_record(
        b"\x00",
        root_lba,
        SECTOR as u32,
        FLAG_DIR,
        &system_use_dot,
    )?);
    dir.extend_from_slice(&dir_record(
        b"\x01",
        root_lba,
        SECTOR as u32,
        FLAG_DIR,
        &[],
    )?);

    for file in files {
        let ident = iso_ident(file.name);
        let mut sysuse = Vec::new();
        sysuse.extend_from_slice(&susp_rr(0x89));
        sysuse.extend_from_slice(&susp_nm(file.name));
        sysuse.extend_from_slice(&susp_px(false));
        sysuse.extend_from_slice(&susp_tf(date));
        dir.extend_from_slice(&dir_record(
            ident.as_bytes(),
            file.lba,
            file.bytes.len() as u32,
            0,
            &sysuse,
        )?);
    }
    if dir.len() > SECTOR {
        return Err(Error::User(
            "seed ISO root directory exceeds one sector".into(),
        ));
    }
    let off = root_lba as usize * SECTOR;
    image[off..off + dir.len()].copy_from_slice(&dir);
    Ok(())
}

fn iso_ident(name: &str) -> String {
    let mut base = String::new();
    let mut ext = String::new();
    let (left, right) = match name.rsplit_once('.') {
        Some((l, r)) => (l, Some(r)),
        None => (name, None),
    };
    for ch in left.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            base.push(ch.to_ascii_uppercase());
        } else {
            base.push('_');
        }
    }
    if base.len() > 26 {
        base.truncate(26);
    }
    if let Some(r) = right {
        for ch in r.chars() {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ext.push(ch.to_ascii_uppercase());
            } else {
                ext.push('_');
            }
        }
    }
    ext.truncate(3);
    format!("{base}.{ext};1")
}

fn dir_record(
    ident: &[u8],
    extent: u32,
    size: u32,
    flags: u8,
    system_use: &[u8],
) -> Result<Vec<u8>> {
    let pad = usize::from(ident.len().is_multiple_of(2));
    let mut total = 33 + ident.len() + pad + system_use.len();
    if !total.is_multiple_of(2) {
        total += 1;
    }
    if total > 255 {
        return Err(Error::User(format!(
            "ISO directory record too large ({} bytes) for identifier {:?}",
            total, ident
        )));
    }
    let mut rec = vec![0u8; total];
    rec[0] = total as u8;
    rec[1] = 0;
    rec[2..10].copy_from_slice(&both32(extent));
    rec[10..18].copy_from_slice(&both32(size));
    rec[18..25].copy_from_slice(&record_date());
    rec[25] = flags;
    rec[26] = 0;
    rec[27] = 0;
    rec[28..32].copy_from_slice(&both16(1));
    rec[32] = ident.len() as u8;
    rec[33..33 + ident.len()].copy_from_slice(ident);
    let sys_start = 33 + ident.len() + pad;
    rec[sys_start..sys_start + system_use.len()].copy_from_slice(system_use);
    Ok(rec)
}

fn susp_sp() -> [u8; 7] {
    [b'S', b'P', 7, 1, 0xBE, 0xEF, 0]
}

fn susp_rr(flags: u8) -> [u8; 5] {
    [b'R', b'R', 5, 1, flags]
}

fn susp_px(is_dir: bool) -> [u8; 36] {
    let mode: u32 = if is_dir { 0o040755 } else { 0o100644 };
    let nlinks: u32 = if is_dir { 2 } else { 1 };
    let mut out = [0u8; 36];
    out[..4].copy_from_slice(b"PX\x24\x01");
    out[4..12].copy_from_slice(&both32(mode));
    out[12..20].copy_from_slice(&both32(nlinks));
    out[20..28].copy_from_slice(&both32(0));
    out[28..36].copy_from_slice(&both32(0));
    out
}

fn susp_tf(date: [u8; 7]) -> [u8; 12] {
    let mut out = [0u8; 12];
    out[..5].copy_from_slice(b"TF\x0c\x01\x02");
    out[5..12].copy_from_slice(&date);
    out
}

fn susp_nm(name: &str) -> Vec<u8> {
    let bytes = name.as_bytes();
    let mut out = Vec::with_capacity(5 + bytes.len());
    out.push(b'N');
    out.push(b'M');
    out.push((5 + bytes.len()) as u8);
    out.push(1);
    out.push(0);
    out.extend_from_slice(bytes);
    out
}

fn write_padded(buf: &mut [u8], off: usize, len: usize, value: &[u8]) {
    for b in &mut buf[off..off + len] {
        *b = b' ';
    }
    let n = value.len().min(len);
    buf[off..off + n].copy_from_slice(&value[..n]);
}

fn both16(v: u16) -> [u8; 4] {
    let mut out = [0u8; 4];
    out[..2].copy_from_slice(&v.to_le_bytes());
    out[2..].copy_from_slice(&v.to_be_bytes());
    out
}

fn both32(v: u32) -> [u8; 8] {
    let mut out = [0u8; 8];
    out[..4].copy_from_slice(&v.to_le_bytes());
    out[4..].copy_from_slice(&v.to_be_bytes());
    out
}

fn put_both16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 4].copy_from_slice(&both16(v));
}

fn put_both32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 8].copy_from_slice(&both32(v));
}

fn record_date() -> [u8; 7] {
    // 2020-01-01 00:00:00 UTC, deterministic for reproducible seed images.
    [120, 1, 1, 0, 0, 0, 0]
}

fn volume_date() -> [u8; 17] {
    let mut out = [0u8; 17];
    out[..16].copy_from_slice(b"2020010100000000");
    out[16] = 0;
    out
}

fn zero_date() -> [u8; 17] {
    let mut out = [0u8; 17];
    out[..16].copy_from_slice(b"0000000000000000");
    out[16] = 0;
    out
}
