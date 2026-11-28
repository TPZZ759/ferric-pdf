//! Outlook & email-client ephemeral attachment cache detection ("Save-As Guard").
//!
//! When a user double-clicks a PDF attachment inside Classic Outlook, New Outlook for Windows,
//! Thunderbird, or Apple Mail (or launches PdfCraft from a shell preview temp copy), the email
//! client opens a read-only or ephemeral file inside a hidden cache folder. Saving edits straight
//! back to that path can silently lose work when the mail client purges its cache.
//!
//! [`is_ephemeral_mail_cache`] detects those ephemeral paths cross-platform, and
//! [`suggested_safe_filename`] produces a clean Save-As filename for the user's Documents folder.

use std::path::Path;

/// Which ephemeral mail cache or temporary preview location a path belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EphemeralCacheKind {
    /// Classic Outlook on Windows (`INetCache\Content.Outlook`, `Temporary Internet Files\Content.Outlook`, `OLK*`).
    ClassicOutlook,
    /// New Outlook for Windows (`Packages\Microsoft.OutlookForWindows*\LocalCache`, `Olk\Attachments`).
    NewOutlook,
    /// Mozilla Thunderbird temporary attachment folder (`pid-*`, `nsmail*`, Thunderbird cache/temp).
    Thunderbird,
    /// Apple Mail temporary downloads/cache on macOS (`Mail Downloads`, `com.apple.mail`).
    AppleMail,
    /// General OS temporary directory or preview staging folder (`%TEMP%`, `/tmp`, `/var/folders/.../T/`).
    OsTemp,
}

impl EphemeralCacheKind {
    /// Short user-facing label describing why Save-As is recommended.
    pub fn label(self) -> &'static str {
        match self {
            Self::ClassicOutlook => "Outlook temporary attachment cache",
            Self::NewOutlook => "New Outlook temporary attachment cache",
            Self::Thunderbird => "Thunderbird temporary attachment cache",
            Self::AppleMail => "Apple Mail temporary downloads folder",
            Self::OsTemp => "temporary folder",
        }
    }
}

/// Normalize a path string cross-platform: replace `\` with `/`, strip verbatim prefixes (`\\?\`),
/// collapse duplicate slashes, and lowercase for case-insensitive matching.
fn normalize_lower(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let replaced = raw.replace('\\', "/");
    let stripped = replaced.strip_prefix("//?/unc/").or_else(|| replaced.strip_prefix("//?/")).unwrap_or(&replaced);
    let mut out = String::with_capacity(stripped.len());
    let mut prev_slash = false;
    for ch in stripped.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower == '/' {
            if !prev_slash {
                out.push('/');
            }
            prev_slash = true;
        } else {
            out.push(lower);
            prev_slash = false;
        }
    }
    out
}

fn segments(norm: &str) -> Vec<&str> {
    norm.split('/').filter(|s| !s.is_empty()).collect()
}

fn has_adjacent(segs: &[&str], a: &str, b: &str) -> bool {
    segs.windows(2).any(|w| w[0] == a && w[1] == b)
}

fn is_olk_cache_segment(seg: &str) -> bool {
    if seg == "olk" {
        return true;
    }
    let Some(suffix) = seg.strip_prefix("olk") else {
        return false;
    };
    (1..=8).contains(&suffix.len()) && suffix.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_pid_segment(seg: &str) -> bool {
    let Some(rest) = seg.strip_prefix("pid-") else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

fn is_macos_var_folders_temp(segs: &[&str]) -> bool {
    // `/private/var/folders/<2>/<hash>/t/...` or `/var/folders/<2>/<hash>/t/...`
    for i in 0..segs.len() {
        if segs[i] == "var" && segs.get(i + 1) == Some(&"folders") && segs.get(i + 4) == Some(&"t") && segs.len() > i + 5 {
            return true;
        }
    }
    false
}

fn is_under_runtime_temp_dir(norm: &str) -> bool {
    let temp = normalize_lower(&std::env::temp_dir());
    let temp_trimmed = temp.trim_end_matches('/');
    if temp_trimmed.is_empty() || temp_trimmed == "/" {
        return false;
    }
    let Some(rest) = norm.strip_prefix(temp_trimmed) else {
        return false;
    };
    rest.starts_with('/') && rest.len() > 1
}

/// Identify which ephemeral mail cache or OS temporary folder `path` lies inside, if any.
pub fn ephemeral_cache_kind(path: &Path) -> Option<EphemeralCacheKind> {
    let norm = normalize_lower(path);
    if norm.is_empty() {
        return None;
    }
    let segs = segments(&norm);
    if segs.is_empty() {
        return None;
    }
    let file_name = segs.last().copied().unwrap_or("");
    let dir_segs = &segs[..segs.len().saturating_sub(1)];

    // 1. New Outlook for Windows (Store / Monarch / WebView2).
    let has_new_outlook_pkg = dir_segs.iter().any(|s| s.starts_with("microsoft.outlookforwindows"));
    if has_new_outlook_pkg && dir_segs.iter().any(|s| matches!(*s, "localcache" | "tempstate" | "ac" | "attachments" | "localstate")) {
        return Some(EphemeralCacheKind::NewOutlook);
    }
    if has_adjacent(dir_segs, "olk", "attachments") {
        return Some(EphemeralCacheKind::NewOutlook);
    }

    // 2. Classic Outlook (Windows): `INetCache\Content.Outlook`, `Temporary Internet Files\Content.Outlook`, `OLK*`.
    if dir_segs.contains(&"content.outlook")
        || has_adjacent(dir_segs, "inetcache", "content.outlook")
        || has_adjacent(dir_segs, "temporary internet files", "content.outlook")
    {
        return Some(EphemeralCacheKind::ClassicOutlook);
    }
    let in_windows_cache_context =
        dir_segs.iter().any(|s| matches!(*s, "inetcache" | "temporary internet files" | "temp" | "tmp" | "microsoft" | "outlook" | "local"));
    if in_windows_cache_context && dir_segs.iter().any(|s| is_olk_cache_segment(s)) {
        // Avoid matching a user folder literally named `Local/OLK` outside Microsoft/Windows/Temp paths:
        let has_cache_anchor =
            dir_segs.iter().any(|s| matches!(*s, "inetcache" | "temporary internet files" | "temp" | "tmp" | "appdata" | "microsoft" | "outlook"));
        if has_cache_anchor {
            return Some(EphemeralCacheKind::ClassicOutlook);
        }
    }

    // 3. Apple Mail (macOS).
    if has_adjacent(dir_segs, "library", "mail downloads")
        || (dir_segs.contains(&"com.apple.mail") && dir_segs.iter().any(|s| matches!(*s, "mail downloads" | "caches" | "folders" | "tmp" | "t")))
    {
        return Some(EphemeralCacheKind::AppleMail);
    }

    // 4. General OS temp check (needed for Thunderbird temp classification too).
    let in_windows_temp =
        has_adjacent(dir_segs, "local", "temp") || has_adjacent(dir_segs, "local settings", "temp") || has_adjacent(dir_segs, "windows", "temp");
    let in_unix_temp = norm.starts_with("/tmp/") || norm.starts_with("/private/tmp/") || norm.starts_with("/var/tmp/");
    let in_macos_temp = is_macos_var_folders_temp(&segs);
    let in_os_temp = in_windows_temp || in_unix_temp || in_macos_temp || is_under_runtime_temp_dir(&norm);

    // 5. Thunderbird temporary attachment cache.
    if dir_segs.contains(&"content.thunderbird")
        || (dir_segs.iter().any(|s| s.contains("thunderbird")) && dir_segs.iter().any(|s| matches!(*s, "temp" | "tmp" | "cache" | "caches")))
        || (in_os_temp
            && (dir_segs.iter().any(|s| is_pid_segment(s) || s.starts_with("mozilla_") || s.starts_with("thunderbird"))
                || file_name.starts_with("nsmail")))
    {
        return Some(EphemeralCacheKind::Thunderbird);
    }

    // 6. OS temp / shell preview staging folders (`%TEMP%\PdfCraftPreview\...`, `/tmp/...`, etc.).
    if in_os_temp {
        return Some(EphemeralCacheKind::OsTemp);
    }

    None
}

/// Returns `true` if `path` resides in an ephemeral email-client attachment cache or OS temporary
/// preview directory where overwriting in place risks losing edits.
pub fn is_ephemeral_mail_cache(path: &Path) -> bool {
    ephemeral_cache_kind(path).is_some()
}

fn is_windows_reserved_stem(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Suggest a clean, cross-platform safe `.pdf` filename for Save-As based on `path`.
///
/// Strips directory components (handling both Windows `\` and Unix `/` separators regardless of
/// host OS), removes forbidden filename characters, avoids Windows reserved device names, and
/// guarantees a `.pdf` extension.
pub fn suggested_safe_filename(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let base = raw.rsplit(['/', '\\']).find(|part| !part.is_empty()).unwrap_or("");

    // Replace forbidden characters (`< > : " / \ | ? *` and control characters) with spaces/underscores.
    let mut cleaned = String::with_capacity(base.len());
    for ch in base.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return "document.pdf".to_string();
    }

    // Separate stem and extension, keeping `.pdf` (normalized lowercase) and replacing ephemeral
    // temp extensions (`.tmp`, `.dat`, `.part`, `.bin`) or missing extensions with `.pdf`.
    let stem = match trimmed.rsplit_once('.') {
        Some((s, ext)) if !s.trim().is_empty() => {
            let ext_lower = ext.to_ascii_lowercase();
            if ext_lower == "pdf" || matches!(ext_lower.as_str(), "tmp" | "temp" | "dat" | "part" | "bin") {
                s.trim().trim_end_matches('.')
            } else {
                trimmed
            }
        }
        _ => trimmed,
    };

    let stem = stem.trim().trim_matches('.');
    if stem.is_empty() || stem.chars().all(|c| c == '_') {
        return "document.pdf".to_string();
    }

    let safe_stem = if is_windows_reserved_stem(stem) { format!("_{stem}") } else { stem.to_string() };
    format!("{safe_stem}.pdf")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_classic_and_new_outlook_cache_paths() {
        let classic_paths = [
            r"C:\Users\Alice\AppData\Local\Microsoft\Windows\INetCache\Content.Outlook\A1B2C3D4\Q3 Invoice.pdf",
            r"c:\users\alice\appdata\local\microsoft\windows\inetcache\content.outlook\99FF0011\Contract.PDF",
            r"C:\Users\Bob\AppData\Local\Microsoft\Windows\Temporary Internet Files\Content.Outlook\7F8E9D01\Quote.pdf",
            r"C:\Users\Bob\AppData\Local\Microsoft\Windows\INetCache\OLK4A\Statement.pdf",
            r"C:\Users\Bob\AppData\Local\Microsoft\Windows\Temporary Internet Files\OLK1234\Receipt.pdf",
            r"\\?\C:\Users\Alice\AppData\Local\Microsoft\Windows\INetCache\Content.Outlook\ABCDEF12\Signed.pdf",
        ];
        for p in classic_paths {
            assert!(is_ephemeral_mail_cache(Path::new(p)), "should flag Classic Outlook path: {p}");
            assert_eq!(ephemeral_cache_kind(Path::new(p)), Some(EphemeralCacheKind::ClassicOutlook), "{p}");
        }

        let new_outlook_paths = [
            r"C:\Users\Alice\AppData\Local\Packages\Microsoft.OutlookForWindows_8wekyb3d8bbwe\LocalCache\Attachments\Invoice.pdf",
            r"C:\Users\Alice\AppData\Local\Packages\Microsoft.OutlookForWindows_8wekyb3d8bbwe\TempState\preview.pdf",
            r"C:\Users\Alice\AppData\Local\Microsoft\Olk\Attachments\ooa-12345\Report.pdf",
            r"C:/Users/Alice/AppData/Local/Microsoft/OLK/Attachments/doc.pdf",
        ];
        for p in new_outlook_paths {
            assert!(is_ephemeral_mail_cache(Path::new(p)), "should flag New Outlook path: {p}");
            assert_eq!(ephemeral_cache_kind(Path::new(p)), Some(EphemeralCacheKind::NewOutlook), "{p}");
        }
    }

    #[test]
    fn detects_thunderbird_apple_mail_and_os_temp_paths() {
        let thunderbird_paths = [
            r"C:\Users\Alice\AppData\Local\Temp\pid-4120\Invoice.pdf",
            r"C:\Users\Alice\AppData\Local\Temp\nsmail-3.pdf",
            "/tmp/pid-9821/Contract.pdf",
            "/tmp/mozilla_alice0/Statement.pdf",
            "/home/bob/.cache/thunderbird/temp/attachment.pdf",
        ];
        for p in thunderbird_paths {
            assert!(is_ephemeral_mail_cache(Path::new(p)), "should flag Thunderbird path: {p}");
            assert_eq!(ephemeral_cache_kind(Path::new(p)), Some(EphemeralCacheKind::Thunderbird), "{p}");
        }

        let apple_mail_paths = [
            "/Users/alice/Library/Containers/com.apple.mail/Data/Library/Mail Downloads/1A2B3C4D/Offer.pdf",
            "/Users/alice/Library/Mail Downloads/Contract.pdf",
            "/Users/alice/Library/Caches/com.apple.mail/Preview/file.pdf",
            "/private/var/folders/ab/cdef12345/T/com.apple.mail/scan.pdf",
        ];
        for p in apple_mail_paths {
            assert!(is_ephemeral_mail_cache(Path::new(p)), "should flag Apple Mail path: {p}");
            assert_eq!(ephemeral_cache_kind(Path::new(p)), Some(EphemeralCacheKind::AppleMail), "{p}");
        }

        let os_temp_paths = [
            r"C:\Users\Alice\AppData\Local\Temp\FerricPdfPreview\stream_01.pdf",
            r"C:\Windows\Temp\preview.pdf",
            "/private/var/folders/xx/abc12345/T/attachment.pdf",
            "/tmp/preview_copy.pdf",
            "/var/tmp/scan_preview.pdf",
        ];
        for p in os_temp_paths {
            assert!(is_ephemeral_mail_cache(Path::new(p)), "should flag OS temp path: {p}");
            assert_eq!(ephemeral_cache_kind(Path::new(p)), Some(EphemeralCacheKind::OsTemp), "{p}");
        }
    }

    #[test]
    fn does_not_flag_normal_user_folders_onedrive_or_network_shares() {
        let safe_paths = [
            r"C:\Users\Alice\Documents\Invoices\2026\Invoice_001.pdf",
            r"C:\Users\Alice\Desktop\Contract_Signed.pdf",
            r"C:\Users\Alice\Downloads\Bank_Statement.pdf",
            r"C:\Users\Alice\OneDrive - Acme Corp\Outlook Exports\Q4 Report.pdf",
            r"C:\Users\Alice\Documents\Polka Music\Sheet.pdf",
            r"C:\Users\Alice\Documents\Folklore\Notes.pdf",
            r"\\fileserver\shared\Accounting\2026\TaxReturn.pdf",
            "/Users/alice/Documents/Mail Archive/2026/Offer.pdf",
            "/home/bob/projects/outlook-notes/spec.pdf",
            "/mnt/nas/finance/audit.pdf",
        ];
        for p in safe_paths {
            assert!(!is_ephemeral_mail_cache(Path::new(p)), "normal user path must not be flagged: {p}");
            assert_eq!(ephemeral_cache_kind(Path::new(p)), None, "{p}");
        }
    }

    #[test]
    fn suggests_clean_safe_filenames_cross_platform() {
        assert_eq!(
            suggested_safe_filename(Path::new(
                r"C:\Users\Alice\AppData\Local\Microsoft\Windows\INetCache\Content.Outlook\8X9Y0Z12\Q3 Invoice 2026.pdf"
            )),
            "Q3 Invoice 2026.pdf"
        );
        assert_eq!(
            suggested_safe_filename(Path::new(r"C:\Users\Alice\AppData\Local\Temp\FerricPdfPreview\Contract_Signed.PDF")),
            "Contract_Signed.pdf"
        );
        assert_eq!(suggested_safe_filename(Path::new("/tmp/attachment_1234.tmp")), "attachment_1234.pdf");
        assert_eq!(suggested_safe_filename(Path::new("/tmp/no_extension")), "no_extension.pdf");
        assert_eq!(suggested_safe_filename(Path::new(r"C:\Temp\bad:name*?.pdf")), "bad_name__.pdf");
        assert_eq!(suggested_safe_filename(Path::new(r"C:\Temp\CON.pdf")), "_CON.pdf");
        assert_eq!(suggested_safe_filename(Path::new("")), "document.pdf");
        assert_eq!(suggested_safe_filename(Path::new("...")), "document.pdf");
    }
}
