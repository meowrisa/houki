use super::{Result, UpdateError};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

pub(super) fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            return Ok(format!("{:x}", hash.finalize()));
        }
        hash.update(&buffer[..n]);
    }
}

fn decode(hex: &str) -> Result<[u8; 32]> {
    const INVALID: UpdateError = UpdateError::Invalid("Invalid SHA-256 checksum.");
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(INVALID);
    }
    let mut bytes = [0; 32];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| INVALID)?;
    }
    Ok(bytes)
}

pub(super) fn verify_checksum(actual: &str, expected: &str) -> Result<()> {
    let (actual, expected) = (decode(actual)?, decode(expected)?);
    // Accumulate every difference, including after the first mismatch.
    let mut diff = 0;
    for i in 0..32 {
        diff |= std::hint::black_box(actual[i] ^ expected[i]);
    }
    if diff == 0 {
        Ok(())
    } else {
        Err(UpdateError::Invalid(
            "SHA-256 checksum mismatch. The update was discarded.",
        ))
    }
}

fn header(path: &Path, magic: &[u8]) -> Result<()> {
    let mut file = File::open(path)?;
    let mut bytes = [0; 4];
    if file.metadata()?.len() < 64
        || file.read_exact(&mut bytes).is_err()
        || !bytes.starts_with(magic)
    {
        return Err(UpdateError::Invalid(
            "The downloaded executable is invalid.",
        ));
    }
    Ok(())
}

pub(super) fn verify_pe_header(path: &Path) -> Result<()> {
    header(path, b"MZ")
}
pub(super) fn verify_elf_header(path: &Path) -> Result<()> {
    header(path, b"\x7fELF")
}

pub(super) fn verify_payload(dir: &Path) -> Result<()> {
    for name in ["houki.exe", "libdave.dll", "assets/twemoji-17.0.3.zip"] {
        let path = dir.join(name);
        if !path.is_file() {
            return Err(UpdateError::Invalid("Incomplete Windows update."));
        }
        if !name.ends_with(".zip") {
            verify_pe_header(&path)?;
        }
    }
    Ok(())
}

const UNSAFE: UpdateError = UpdateError::Invalid("Unsafe path in the Windows update.");
const INVALID_ZIP: UpdateError = UpdateError::Invalid("Invalid Windows update archive.");
const LIMIT: UpdateError = UpdateError::Invalid("Windows update archive is too large.");

fn archive_path(name: &str) -> Result<PathBuf> {
    // Interpret both separator styles even when testing on Unix. Also reject NTFS
    // alternate streams, drive prefixes, device names and trailing-dot aliases.
    let mut path = PathBuf::new();
    let name = name.strip_suffix(['/', '\\']).unwrap_or(name);
    for part in name.split(['/', '\\']) {
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        if part.is_empty()
            || part.ends_with(['.', ' '])
            || part.contains([':', '\0'])
            || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit())
        {
            return Err(UNSAFE);
        }
        path.push(part);
    }
    Ok(path)
}

pub(super) fn extract_windows_zip_verified(archive: &Path, staging: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(archive)?).map_err(|_| INVALID_ZIP)?;
    if zip.len() > 256 {
        return Err(LIMIT);
    }
    // Start with an empty private tree. No pre-existing links can be followed.
    if !staging.exists() {
        fs::create_dir(staging)?;
    }
    if staging.symlink_metadata()?.file_type().is_symlink()
        || fs::read_dir(staging)?.next().is_some()
    {
        return Err(UNSAFE);
    }
    let root = staging.canonicalize()?;
    let mut remaining = 512 * 1024 * 1024u64;
    for index in 0..zip.len() {
        let entry = zip.by_index(index).map_err(|_| INVALID_ZIP)?;
        if entry.is_symlink() || entry.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000) {
            return Err(UNSAFE);
        }
        let relative = archive_path(&entry.name().map_err(|_| INVALID_ZIP)?)?;
        let path = root.join(relative);
        let dir = if entry.is_dir() {
            &path
        } else {
            path.parent().ok_or(UNSAFE)?
        };
        fs::create_dir_all(dir)?;
        if !dir.canonicalize()?.starts_with(&root) {
            return Err(UNSAFE);
        }
        if !entry.is_dir() {
            if entry.size() > remaining {
                return Err(LIMIT);
            }
            let mut out = File::create_new(path)?;
            let written = io::copy(&mut entry.take(remaining + 1), &mut out)?;
            remaining = remaining.checked_sub(written).ok_or(LIMIT)?;
        }
    }
    verify_payload(&root)
}
