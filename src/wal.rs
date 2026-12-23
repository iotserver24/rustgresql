//! Write-ahead log + snapshot persistence.
//!
//! Statement-logged WAL: every mutating statement is appended (framed,
//! CRC-checked) before its commit is acknowledged. Snapshots are SQL dumps
//! (CREATE TABLE + INSERT literals), so recovery = execute dump + replay WAL
//! tail through the ordinary executor. One code path, no second storage
//! format to keep compatible.

use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Write};
use std::path::Path;

/// Record framing: [u32 len][u32 crc32][payload bytes].
/// Payload = one SQL statement (or control line) encoded UTF-8.

pub struct Wal {
    file: File,
    path: String,
    /// Bytes written since the last sync (drives auto-checkpoint).
    pub unsynced_bytes: u64,
    /// Auto-checkpoint after this many WAL bytes (keeps replay bounded).
    pub checkpoint_every: u64,
}

impl Wal {
    /// WAL size in bytes on disk (for checkpoint decisions).
    pub fn size_on_disk(&self) -> u64 {
        std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0)
    }

    /// Path of the companion snapshot file.
    pub fn snapshot_path(&self) -> String {
        self.path.replace("wal.log", "snapshot.sql")
    }
}

fn crc32(data: &[u8]) -> u32 {
    // Bitwise CRC-32 (IEEE), no table — fine for our write volume.
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

impl Wal {
    pub fn open(path: &str) -> std::io::Result<Wal> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let unsynced_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        Ok(Wal { file, path: path.to_string(), unsynced_bytes, checkpoint_every: 8 * 1024 * 1024 })
    }

    /// Append one statement and flush to the OS. Returns bytes written.
    pub fn append(&mut self, sql: &str) -> std::io::Result<u64> {
        let payload = sql.as_bytes();
        let mut rec = Vec::with_capacity(payload.len() + 8);
        rec.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        rec.extend_from_slice(&crc32(payload).to_le_bytes());
        rec.extend_from_slice(payload);
        self.file.write_all(&rec)?;
        self.unsynced_bytes += rec.len() as u64;
        Ok(rec.len() as u64)
    }

    /// fsync — the durability barrier (call at commit boundaries).
    pub fn sync(&mut self) -> std::io::Result<()> {
        self.file.flush()?;
        self.file.sync_data()?;
        self.unsynced_bytes = 0;
        Ok(())
    }

    /// Replace the WAL with fresh (empty) content after a snapshot.
    pub fn reset(&mut self) -> std::io::Result<()> {
        self.file = OpenOptions::new().create(true).write(true).truncate(true).open(&self.path)?;
        self.unsynced_bytes = 0;
        Ok(())
    }
}

/// Read all valid records; stops at the first torn/corrupt frame (crash tail).
pub fn read_all(path: &str) -> std::io::Result<Vec<String>> {
    let mut out = Vec::new();
    if !Path::new(path).exists() {
        return Ok(out);
    }
    let mut data = Vec::new();
    BufReader::new(File::open(path)?).read_to_end(&mut data)?;
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let len = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
        let crc = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap());
        let start = pos + 8;
        if len > data.len().saturating_sub(start) {
            break; // torn tail
        }
        let payload = &data[start..start + len];
        if crc32(payload) != crc {
            break; // corrupt frame — replay only what validated
        }
        match String::from_utf8(payload.to_vec()) {
            Ok(s) => out.push(s),
            Err(_) => break,
        }
        pos = start + len;
    }
    Ok(out)
}
