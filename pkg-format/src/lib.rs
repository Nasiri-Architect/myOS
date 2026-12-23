// pkg-format/src/lib.rs
#![no_std]

//! Canonical binary `.pkg` archive format (`MYOSPKG1`) with Ed25519 signatures.
//!
//! Layout (all integers little-endian):
//!   0..8    magic = "MYOSPKG1"
//!   8..12   version = 1 (u32)
//!   12..16  payload_len (u32) = bytes of canonical manifest + wasm + asset
//!   16..48  signer_pubkey ([u8; 32])
//!   48..112 ed25519_sig ([u8; 64]) over `archive[112..112 + payload_len]`
//!   112..   payload:
//!             Manifest Header (fixed):
//!               id_len (u16), ver_len (u16), entry_len (u16), perm_count (u16),
//!               quota_bytes (u64),
//!               min_cols (u8), min_rows (u8), max_cols (u8), max_rows (u8),
//!               pref_cols (u8), pref_rows (u8), allow_fullscreen (u8), pad (u8),
//!               wasm_len (u32), asset_len (u32)
//!             Strings: id bytes, ver bytes, entry bytes
//!             Permissions[perm_count]: bit (u32), reason_len (u16), reason bytes
//!             wasm bytes (`wasm_len`)
//!             asset bytes (`asset_len`) — e.g. bundled TTF font for self-contained apps.

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

use ed25519_compact::{KeyPair, PublicKey, Seed, Signature};

pub const PKG_MAGIC: [u8; 8] = *b"MYOSPKG1";
pub const PKG_VERSION: u32 = 1;
pub const PKG_HEADER_SIZE: usize = 112;
pub const MAX_PERMISSIONS: usize = 8;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PkgError {
    Truncated,
    BadMagic,
    BadVersion,
    BadSignature,
    UntrustedKey,
    InvalidManifest,
    BadKey,
}

#[derive(Clone, Debug)]
pub struct PermRequest {
    pub bit: u32,
    pub reason: String,
}

#[derive(Clone, Debug)]
pub struct Manifest {
    pub id: String,
    pub version: String,
    pub entry: String,
    pub quota_bytes: u64,
    pub min_cols: u8,
    pub min_rows: u8,
    pub max_cols: u8,
    pub max_rows: u8,
    pub pref_cols: u8,
    pub pref_rows: u8,
    pub allow_fullscreen: bool,
    pub permissions: Vec<PermRequest>,
}

impl Manifest {
    pub fn declared_mask(&self) -> u32 {
        let mut mask = 0u32;
        for p in &self.permissions {
            mask |= p.bit;
        }
        mask
    }
}

pub struct VerifiedPackage<'a> {
    pub manifest: Manifest,
    pub wasm: &'a [u8],
    pub asset: &'a [u8],
    pub signer_pubkey: [u8; 32],
}

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn read_u16(b: &[u8], off: &mut usize) -> Result<u16, PkgError> {
    let end = off.checked_add(2).ok_or(PkgError::Truncated)?;
    let s = b.get(*off..end).ok_or(PkgError::Truncated)?;
    *off = end;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32(b: &[u8], off: &mut usize) -> Result<u32, PkgError> {
    let end = off.checked_add(4).ok_or(PkgError::Truncated)?;
    let s = b.get(*off..end).ok_or(PkgError::Truncated)?;
    *off = end;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_u64(b: &[u8], off: &mut usize) -> Result<u64, PkgError> {
    let end = off.checked_add(8).ok_or(PkgError::Truncated)?;
    let s = b.get(*off..end).ok_or(PkgError::Truncated)?;
    *off = end;
    Ok(u64::from_le_bytes(s.try_into().unwrap()))
}

fn read_str(b: &[u8], off: &mut usize, len: usize) -> Result<String, PkgError> {
    let end = off.checked_add(len).ok_or(PkgError::Truncated)?;
    let s = b.get(*off..end).ok_or(PkgError::Truncated)?;
    *off = end;
    let text = core::str::from_utf8(s).map_err(|_| PkgError::InvalidManifest)?;
    Ok(String::from(text))
}

pub fn pubkey_from_seed(seed_bytes: &[u8; 32]) -> Result<[u8; 32], PkgError> {
    let seed = Seed::from_slice(seed_bytes).map_err(|_| PkgError::BadKey)?;
    let kp = KeyPair::from_seed(seed);
    let mut out = [0u8; 32];
    out.copy_from_slice(kp.pk.as_ref());
    Ok(out)
}

/// Builds and signs a canonical `.pkg` archive using the user's Ed25519 seed.
pub fn build_signed_pkg(
    manifest: &Manifest,
    wasm: &[u8],
    asset: &[u8],
    seed_bytes: &[u8; 32],
) -> Result<Vec<u8>, PkgError> {
    if manifest.permissions.len() > MAX_PERMISSIONS {
        return Err(PkgError::InvalidManifest);
    }
    let mut payload = Vec::with_capacity(64 + wasm.len() + asset.len());
    push_u16(&mut payload, manifest.id.len() as u16);
    push_u16(&mut payload, manifest.version.len() as u16);
    push_u16(&mut payload, manifest.entry.len() as u16);
    push_u16(&mut payload, manifest.permissions.len() as u16);
    push_u64(&mut payload, manifest.quota_bytes);
    payload.push(manifest.min_cols);
    payload.push(manifest.min_rows);
    payload.push(manifest.max_cols);
    payload.push(manifest.max_rows);
    payload.push(manifest.pref_cols);
    payload.push(manifest.pref_rows);
    payload.push(u8::from(manifest.allow_fullscreen));
    payload.push(0);
    push_u32(&mut payload, wasm.len() as u32);
    push_u32(&mut payload, asset.len() as u32);

    payload.extend_from_slice(manifest.id.as_bytes());
    payload.extend_from_slice(manifest.version.as_bytes());
    payload.extend_from_slice(manifest.entry.as_bytes());

    for p in &manifest.permissions {
        push_u32(&mut payload, p.bit);
        push_u16(&mut payload, p.reason.len() as u16);
        payload.extend_from_slice(p.reason.as_bytes());
    }
    payload.extend_from_slice(wasm);
    payload.extend_from_slice(asset);

    let seed = Seed::from_slice(seed_bytes).map_err(|_| PkgError::BadKey)?;
    let kp = KeyPair::from_seed(seed);
    let sig = kp.sk.sign(&payload, None);

    let mut out = Vec::with_capacity(PKG_HEADER_SIZE + payload.len());
    out.extend_from_slice(&PKG_MAGIC);
    push_u32(&mut out, PKG_VERSION);
    push_u32(&mut out, payload.len() as u32);
    out.extend_from_slice(kp.pk.as_ref());
    out.extend_from_slice(sig.as_ref());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Verifies header, trusted user Ed25519 key, signature, and decodes manifest + payload slices.
pub fn verify_and_parse<'a>(
    archive: &'a [u8],
    trusted_pubkey: &[u8; 32],
) -> Result<VerifiedPackage<'a>, PkgError> {
    if archive.len() < PKG_HEADER_SIZE {
        return Err(PkgError::Truncated);
    }
    if archive[0..8] != PKG_MAGIC {
        return Err(PkgError::BadMagic);
    }
    let version = u32::from_le_bytes(archive[8..12].try_into().unwrap());
    if version != PKG_VERSION {
        return Err(PkgError::BadVersion);
    }
    let payload_len = u32::from_le_bytes(archive[12..16].try_into().unwrap()) as usize;
    let payload_end = PKG_HEADER_SIZE
        .checked_add(payload_len)
        .ok_or(PkgError::Truncated)?;
    let payload = archive
        .get(PKG_HEADER_SIZE..payload_end)
        .ok_or(PkgError::Truncated)?;

    let mut signer_pubkey = [0u8; 32];
    signer_pubkey.copy_from_slice(&archive[16..48]);
    if &signer_pubkey != trusted_pubkey {
        return Err(PkgError::UntrustedKey);
    }

    let pk = PublicKey::from_slice(&signer_pubkey).map_err(|_| PkgError::BadKey)?;
    let sig = Signature::from_slice(&archive[48..112]).map_err(|_| PkgError::BadSignature)?;
    pk.verify(payload, &sig).map_err(|_| PkgError::BadSignature)?;

    let mut off = 0usize;
    let id_len = read_u16(payload, &mut off)? as usize;
    let ver_len = read_u16(payload, &mut off)? as usize;
    let entry_len = read_u16(payload, &mut off)? as usize;
    let perm_count = read_u16(payload, &mut off)? as usize;
    if perm_count > MAX_PERMISSIONS {
        return Err(PkgError::InvalidManifest);
    }
    let quota_bytes = read_u64(payload, &mut off)?;
    if off + 8 > payload.len() {
        return Err(PkgError::Truncated);
    }
    let min_cols = payload[off];
    let min_rows = payload[off + 1];
    let max_cols = payload[off + 2];
    let max_rows = payload[off + 3];
    let pref_cols = payload[off + 4];
    let pref_rows = payload[off + 5];
    let allow_fullscreen = payload[off + 6] != 0;
    off += 8;

    let wasm_len = read_u32(payload, &mut off)? as usize;
    let asset_len = read_u32(payload, &mut off)? as usize;

    let id = read_str(payload, &mut off, id_len)?;
    let version_str = read_str(payload, &mut off, ver_len)?;
    let entry = read_str(payload, &mut off, entry_len)?;

    let mut permissions = Vec::with_capacity(perm_count);
    for _ in 0..perm_count {
        let bit = read_u32(payload, &mut off)?;
        let reason_len = read_u16(payload, &mut off)? as usize;
        let reason = read_str(payload, &mut off, reason_len)?;
        permissions.push(PermRequest { bit, reason });
    }

    let wasm_end = off.checked_add(wasm_len).ok_or(PkgError::Truncated)?;
    let wasm = payload.get(off..wasm_end).ok_or(PkgError::Truncated)?;
    off = wasm_end;

    let asset_end = off.checked_add(asset_len).ok_or(PkgError::Truncated)?;
    let asset = payload.get(off..asset_end).ok_or(PkgError::Truncated)?;

    Ok(VerifiedPackage {
        manifest: Manifest {
            id,
            version: version_str,
            entry,
            quota_bytes,
            min_cols,
            min_rows,
            max_cols,
            max_rows,
            pref_cols,
            pref_rows,
            allow_fullscreen,
            permissions,
        },
        wasm,
        asset,
        signer_pubkey,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn signs_verifies_and_rejects_tampering() {
        let seed = [0x42u8; 32];
        let wrong_seed = [0x99u8; 32];
        let pk = pubkey_from_seed(&seed).unwrap();
        let wrong_pk = pubkey_from_seed(&wrong_seed).unwrap();

        let manifest = Manifest {
            id: String::from("org.myos.sample"),
            version: String::from("1.0.0"),
            entry: String::from("app_init"),
            quota_bytes: 65536,
            min_cols: 2,
            min_rows: 2,
            max_cols: 16,
            max_rows: 9,
            pref_cols: 4,
            pref_rows: 4,
            allow_fullscreen: true,
            permissions: vec![PermRequest {
                bit: 1,
                reason: String::from("Save settings"),
            }],
        };
        let pkg = build_signed_pkg(&manifest, b"\0asm\x01\0\0\0", b"font-blob", &seed).unwrap();

        let ok = verify_and_parse(&pkg, &pk).unwrap();
        assert_eq!(ok.manifest.id, "org.myos.sample");
        assert_eq!(ok.manifest.declared_mask(), 1);
        assert_eq!(ok.wasm, b"\0asm\x01\0\0\0");
        assert_eq!(ok.asset, b"font-blob");

        // Wrong key rejected.
        assert_eq!(verify_and_parse(&pkg, &wrong_pk).err(), Some(PkgError::UntrustedKey));

        // Tampered payload rejected.
        let mut tampered = pkg.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert_eq!(verify_and_parse(&tampered, &pk).err(), Some(PkgError::BadSignature));
    }
}
