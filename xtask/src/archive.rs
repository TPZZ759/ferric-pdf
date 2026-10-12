//! Pulling one member out of a downloaded archive, for `[[fetched]]` entries of `ATTRIBUTION.toml`
//! that name an archive (`archive_sha256` and `member`). Many fonts are only published inside a
//! release `.zip` or `.tar.gz`; the manifest pins the archive's SHA-256 *and* the member's, so every
//! byte that reaches `assets/models` is still hash-checked.
//!
//! Pure Rust (`zip` with deflate only, `flate2`, `tar`). Archives are untrusted until their hash
//! matched: sizes are bounded, member names are only looked up (never joined to a path), and
//! nothing is extracted but the one member. xz and bzip2 archives are not supported (their decoders
//! are C or large); pick the `.zip` or `.tar.gz` of the same release.

use std::io::Read;

use anyhow::{Context, Result, bail};

use crate::assets::sha256_hex;

/// Largest archive that is downloaded or opened.
pub const MAX_ARCHIVE: u64 = 200 << 20;
/// Largest member that is extracted.
pub const MAX_MEMBER: u64 = 64 << 20;
/// Most a `.tar.gz` may inflate to while it is searched for its member.
const MAX_TAR_STREAM: u64 = 1 << 30;

/// The archive formats the fetcher reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Zip,
    TarGz,
}

/// The format a URL names by its extension (query and fragment ignored), or an error listing what is
/// supported.
pub fn format_of(url: &str) -> Result<Format> {
    let path = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
    if path.ends_with(".zip") {
        Ok(Format::Zip)
    } else if path.ends_with(".tar.gz") || path.ends_with(".tgz") {
        Ok(Format::TarGz)
    } else {
        bail!("{url}: unsupported archive type (supported: .zip, .tar.gz, .tgz)")
    }
}

/// Whether `member` is a plain relative path inside an archive: no empty, `.` or `..` component, no
/// backslash, no drive letter, no leading slash.
pub fn member_name_ok(member: &str) -> bool {
    !member.is_empty()
        && !member.starts_with('/')
        && !member.contains('\\')
        && !member.contains(':')
        && !member.contains('\0')
        && member.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
}

/// The bytes of `member` in `archive`. The member must be a regular file of at most `max_member`
/// bytes whose content is as long as the archive declares.
pub fn extract_member(format: Format, archive: &[u8], member: &str, max_member: u64) -> Result<Vec<u8>> {
    if !member_name_ok(member) {
        bail!("`{member}` is not a plain relative archive path");
    }
    if archive.len() as u64 > MAX_ARCHIVE {
        bail!("archive is larger than {} MB", MAX_ARCHIVE >> 20);
    }
    match format {
        Format::Zip => zip_member(archive, member, max_member),
        Format::TarGz => tar_gz_member(archive, member, max_member),
    }
}

/// Read at most `max` bytes, and fail if the source has more or a different count than `declared`.
fn read_bounded(src: impl Read, declared: u64, max: u64, what: &str) -> Result<Vec<u8>> {
    if declared > max {
        bail!("{what} is {declared} bytes, over the {max} byte limit");
    }
    // `declared` is below `max` here, so the allocation is bounded (and capped further for safety).
    let mut out = Vec::with_capacity(usize::try_from(declared.min(1 << 24)).unwrap_or(0));
    src.take(max.saturating_add(1)).read_to_end(&mut out).with_context(|| format!("reading {what}"))?;
    if out.len() as u64 > max {
        bail!("{what} inflates past the {max} byte limit");
    }
    if out.len() as u64 != declared {
        bail!("{what} is {} bytes but the archive declares {declared}", out.len());
    }
    Ok(out)
}

fn zip_member(archive: &[u8], member: &str, max_member: u64) -> Result<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(archive)).context("not a readable zip archive")?;
    let file = zip.by_name(member).with_context(|| format!("`{member}` is not in the zip archive"))?;
    if !file.is_file() {
        bail!("`{member}` is not a regular file");
    }
    let declared = file.size();
    read_bounded(file, declared, max_member, member)
}

fn tar_gz_member(archive: &[u8], member: &str, max_member: u64) -> Result<Vec<u8>> {
    let stream = flate2::read::GzDecoder::new(archive).take(MAX_TAR_STREAM);
    let mut tar = tar::Archive::new(stream);
    for entry in tar.entries().context("not a readable tar.gz archive")? {
        let entry = entry.context("corrupt tar entry")?;
        let path = entry.path().context("tar entry with an unreadable name")?;
        let name = path.to_string_lossy().replace('\\', "/");
        if name.strip_prefix("./").unwrap_or(&name) != member {
            continue;
        }
        if !entry.header().entry_type().is_file() {
            bail!("`{member}` is not a regular file");
        }
        let declared = entry.size();
        return read_bounded(entry, declared, max_member, member);
    }
    bail!("`{member}` is not in the tar.gz archive")
}

/// The verified bytes of one archive member: the archive must hash to `archive_sha256` before it is
/// opened, and the member must hash to `member_sha256` before it is returned.
pub fn verified_member(url: &str, archive: &[u8], archive_sha256: &str, member: &str, member_sha256: &str) -> Result<Vec<u8>> {
    let got = sha256_hex(archive);
    if got != archive_sha256 {
        bail!("{url}: archive SHA-256 mismatch (expected {archive_sha256}, got {got}); refusing to open it");
    }
    let bytes = extract_member(format_of(url)?, archive, member, MAX_MEMBER).with_context(|| format!("{url}: member `{member}`"))?;
    let got = sha256_hex(&bytes);
    if got != member_sha256 {
        bail!("{url}: member `{member}` SHA-256 mismatch (expected {member_sha256}, got {got}); refusing to use it");
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn zip_of(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, data, deflate) in entries {
            let method = if *deflate { zip::CompressionMethod::Deflated } else { zip::CompressionMethod::Stored };
            w.start_file(*name, zip::write::SimpleFileOptions::default().compression_method(method)).unwrap();
            w.write_all(data).unwrap();
        }
        w.add_directory("dir/", zip::write::SimpleFileOptions::default()).unwrap();
        w.finish().unwrap().into_inner()
    }

    fn tar_gz_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for (name, data) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, name, *data).unwrap();
        }
        let tar = b.into_inner().unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&tar).unwrap();
        gz.finish().unwrap()
    }

    #[test]
    fn a_zip_member_is_extracted_stored_or_deflated() {
        let big = vec![7u8; 100_000];
        let z = zip_of(&[("fonts/A.ttf", b"alpha", false), ("fonts/B.ttf", &big, true), ("README", b"hi", true)]);
        assert_eq!(extract_member(Format::Zip, &z, "fonts/A.ttf", MAX_MEMBER).unwrap(), b"alpha");
        assert_eq!(extract_member(Format::Zip, &z, "fonts/B.ttf", MAX_MEMBER).unwrap(), big);
        // Neighbours, wrong case and a directory are not the member.
        assert!(extract_member(Format::Zip, &z, "fonts/C.ttf", MAX_MEMBER).is_err());
        assert!(extract_member(Format::Zip, &z, "fonts/a.ttf", MAX_MEMBER).is_err());
        assert!(extract_member(Format::Zip, &z, "dir/", MAX_MEMBER).is_err());
    }

    #[test]
    fn a_tar_gz_member_is_extracted() {
        let t = tar_gz_of(&[("pkg/one.ttf", b"one"), ("pkg/two.ttf", b"two!")]);
        assert_eq!(extract_member(Format::TarGz, &t, "pkg/two.ttf", MAX_MEMBER).unwrap(), b"two!");
        assert_eq!(extract_member(Format::TarGz, &t, "pkg/one.ttf", MAX_MEMBER).unwrap(), b"one");
        assert!(extract_member(Format::TarGz, &t, "pkg/three.ttf", MAX_MEMBER).is_err());
        assert!(extract_member(Format::TarGz, &t, "pkg", MAX_MEMBER).is_err());
    }

    #[test]
    fn members_over_the_limit_are_refused_before_and_while_reading() {
        let z = zip_of(&[("big.bin", &vec![0u8; 5000], true)]);
        assert!(extract_member(Format::Zip, &z, "big.bin", 5000).is_ok());
        let e = extract_member(Format::Zip, &z, "big.bin", 4999).unwrap_err().to_string();
        assert!(e.contains("limit"), "{e}");
        let t = tar_gz_of(&[("big.bin", &vec![0u8; 5000])]);
        assert!(extract_member(Format::TarGz, &t, "big.bin", 4999).unwrap_err().to_string().contains("limit"));
        // A source longer than it declared is cut off, not buffered whole.
        let e = read_bounded(std::io::repeat(1).take(10_000), 10, 100, "x").unwrap_err().to_string();
        assert!(e.contains("limit"), "{e}");
        // ... and one shorter than it declared is an error too.
        assert!(read_bounded(&b"abc"[..], 10, 100, "x").unwrap_err().to_string().contains("declares"));
    }

    #[test]
    fn hostile_names_and_garbage_archives_fail_cleanly() {
        let z = zip_of(&[("a/b.ttf", b"x", false)]);
        for bad in ["", "/a/b.ttf", "../b.ttf", "a/../b.ttf", "a//b.ttf", "a\\b.ttf", "C:/b.ttf", "./a/b.ttf", "a/b.ttf/", "a\0b"] {
            assert!(!member_name_ok(bad), "{bad:?}");
            assert!(extract_member(Format::Zip, &z, bad, MAX_MEMBER).is_err(), "{bad:?}");
        }
        assert!(member_name_ok("a/b.ttf"));
        for fmt in [Format::Zip, Format::TarGz] {
            assert!(extract_member(fmt, b"", "a", MAX_MEMBER).is_err());
            assert!(extract_member(fmt, b"PK\x03\x04 not really", "a", MAX_MEMBER).is_err());
            assert!(extract_member(fmt, &z[..z.len() / 2], "a/b.ttf", MAX_MEMBER).is_err());
        }
    }

    #[test]
    fn the_format_comes_from_the_url_extension() {
        assert_eq!(format_of("https://x.org/a/Release.ZIP").unwrap(), Format::Zip);
        assert_eq!(format_of("https://x.org/a.zip?raw=1").unwrap(), Format::Zip);
        assert_eq!(format_of("https://x.org/a-1.0.tar.gz").unwrap(), Format::TarGz);
        assert_eq!(format_of("https://x.org/a.tgz").unwrap(), Format::TarGz);
        for unsupported in ["https://x.org/a.tar.xz", "https://x.org/a.tar.bz2", "https://x.org/a.ttf", "https://x.org/zip"] {
            assert!(format_of(unsupported).unwrap_err().to_string().contains("unsupported archive"), "{unsupported}");
        }
    }

    #[test]
    fn both_hashes_must_match_before_a_member_is_trusted() {
        let z = zip_of(&[("f.ttf", b"font bytes", true)]);
        let (zh, mh) = (sha256_hex(&z), sha256_hex(b"font bytes"));
        let url = "https://example.org/r.zip";
        assert_eq!(verified_member(url, &z, &zh, "f.ttf", &mh).unwrap(), b"font bytes");
        // Wrong archive hash: refused before the archive is opened (it need not even parse).
        let e = verified_member(url, b"garbage", &zh, "f.ttf", &mh).unwrap_err().to_string();
        assert!(e.contains("archive SHA-256 mismatch"), "{e}");
        let e = verified_member(url, &z, &"0".repeat(64), "f.ttf", &mh).unwrap_err().to_string();
        assert!(e.contains("archive SHA-256 mismatch"), "{e}");
        // Right archive, wrong member hash, missing member, unsupported format.
        let e = verified_member(url, &z, &zh, "f.ttf", &"0".repeat(64)).unwrap_err().to_string();
        assert!(e.contains("member `f.ttf` SHA-256 mismatch"), "{e}");
        assert!(verified_member(url, &z, &zh, "g.ttf", &mh).is_err());
        assert!(verified_member("https://example.org/r.tar.xz", &z, &zh, "f.ttf", &mh).is_err());
        // The same through a tar.gz.
        let t = tar_gz_of(&[("d/f.ttf", b"font bytes")]);
        assert_eq!(verified_member("https://example.org/r.tar.gz", &t, &sha256_hex(&t), "d/f.ttf", &mh).unwrap(), b"font bytes");
    }
}
