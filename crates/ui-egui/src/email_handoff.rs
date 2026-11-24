//! 1-Click "Email This PDF (Outlook)" desktop handoff.
//!
//! Launches a classic Windows Outlook draft with the active PDF pre-attached via safe PowerShell
//! COM automation (`New-Object -ComObject Outlook.Application`), with zero `unsafe` code and
//! strict literal escaping against path/subject injection. Falls back gracefully to revealing the
//! PDF in File Explorer plus opening a `mailto:` draft when Outlook COM is unavailable.

use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

use base64::Engine as _;

use crate::PdfCraftApp;

const MAX_SUBJECT_CHARS: usize = 240;

/// Result of attempting to hand a PDF off to an email draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffOutcome {
    /// Classic Outlook opened a compose window with the PDF attached.
    OutlookDraftOpened,
    /// Outlook COM was unavailable; fallback notice describes what was opened instead.
    FallbackExplorerAndMailto(String),
}

/// Sanitize an email subject line: replace control characters with spaces, trim, and clamp length.
pub fn sanitize_subject(subject: &str) -> String {
    let cleaned: String =
        subject.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ");
    let truncated: String = cleaned.chars().take(MAX_SUBJECT_CHARS).collect();
    if truncated.is_empty() { "PDF Document".to_owned() } else { truncated }
}

/// Validate a filesystem path before passing it into a PowerShell literal.
///
/// Rejects empty paths, non-UTF-8 paths, and any NUL / CR / LF control characters.
pub fn validate_pdf_path(pdf_path: &Path) -> Result<String, String> {
    let raw = pdf_path.to_str().ok_or_else(|| "PDF path is not valid UTF-8".to_owned())?;
    if raw.trim().is_empty() {
        return Err("PDF path is empty".to_owned());
    }
    if raw.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Err("PDF path contains invalid control characters".to_owned());
    }
    Ok(raw.to_owned())
}

/// Escape `value` as a safe, non-interpolating PowerShell single-quoted expression.
///
/// Inside PowerShell single quotes `'...'`, `$`, `$(...)`, backticks, double quotes, semicolons
/// and pipes are strictly literal. ASCII `'` is doubled to `''`, and PowerShell 5.1's Unicode
/// curly single quotes (`U+2018`..=`U+201B`) are emitted via `[char]0x....` concatenation so both
/// Windows PowerShell 5.1 and PowerShell 7+ reproduce the exact literal string with zero injection
/// surface.
pub fn ps_single_quote(value: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    let flush = |buf: &mut String, out: &mut Vec<String>| {
        if !buf.is_empty() || out.is_empty() {
            let mut literal = String::with_capacity(buf.len() + 2);
            literal.push('\'');
            literal.push_str(buf);
            literal.push('\'');
            out.push(literal);
            buf.clear();
        }
    };
    for ch in value.chars() {
        match ch {
            '\'' => current.push_str("''"),
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => {
                if !current.is_empty() {
                    flush(&mut current, &mut parts);
                }
                parts.push(format!("[char]0x{:04X}", u32::from(ch)));
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() || parts.is_empty() {
        flush(&mut current, &mut parts);
    }
    parts.join(" + ")
}

/// Build the self-contained PowerShell script that opens an Outlook compose draft with `pdf_path`
/// attached and `subject` pre-filled.
///
/// Pure string builder suitable for dry-run inspection and injection-safety unit tests.
pub fn build_outlook_powershell_script(pdf_path: &Path, subject: &str) -> Result<String, String> {
    let path_str = validate_pdf_path(pdf_path)?;
    let safe_subject = sanitize_subject(subject);
    let quoted_path = ps_single_quote(&path_str);
    let quoted_subject = ps_single_quote(&safe_subject);
    Ok(format!(
        "$ErrorActionPreference = 'Stop'\n\
         $pdfPath = {quoted_path}\n\
         $subject = {quoted_subject}\n\
         if (-not (Test-Path -LiteralPath $pdfPath -PathType Leaf)) {{\n\
             throw 'PDF attachment file was not found.'\n\
         }}\n\
         $outlook = New-Object -ComObject Outlook.Application\n\
         $mail = $outlook.CreateItem(0)\n\
         $mail.Subject = $subject\n\
         $null = $mail.Attachments.Add($pdfPath)\n\
         $mail.Display($false)\n"
    ))
}

/// Encode a PowerShell script as UTF-16LE Base64 for `-EncodedCommand`.
pub fn encode_powershell_command(script: &str) -> String {
    let mut bytes = Vec::with_capacity(script.len().saturating_mul(2));
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Build a properly percent-encoded `mailto:` URL for the graceful fallback path.
pub fn build_mailto_url(subject: &str) -> String {
    let clean = sanitize_subject(subject);
    let mut encoded = String::with_capacity(clean.len() + 16);
    for b in clean.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(*b));
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("mailto:?subject={encoded}")
}

/// Derive a clean default email subject from a PDF document name.
pub fn default_subject_for_name(doc_name: &str) -> String {
    let trimmed = doc_name.trim();
    let stem = trimmed.strip_suffix(".pdf").or_else(|| trimmed.strip_suffix(".PDF")).unwrap_or(trimmed);
    sanitize_subject(stem)
}

/// Open a classic Windows Outlook draft with `pdf_path` attached and `subject` pre-filled,
/// falling back gracefully to Explorer reveal + `mailto:` when Outlook COM is unavailable.
pub fn open_in_outlook_draft(pdf_path: &Path, subject: &str) -> Result<(), String> {
    open_in_outlook_draft_with_fallback(pdf_path, subject).map(|_| ())
}

/// Like [`open_in_outlook_draft`], returning which handoff path succeeded so the UI can show an
/// accurate toast notification.
pub fn open_in_outlook_draft_with_fallback(pdf_path: &Path, subject: &str) -> Result<HandoffOutcome, String> {
    let script = build_outlook_powershell_script(pdf_path, subject)?;
    #[cfg(target_os = "windows")]
    {
        if !pdf_path.is_file() {
            return Err(format!("PDF file not found: {}", pdf_path.display()));
        }
        let encoded = encode_powershell_command(&script);
        let output = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-EncodedCommand", &encoded])
            .output();
        match output {
            Ok(out) if out.status.success() => Ok(HandoffOutcome::OutlookDraftOpened),
            _ => {
                // Graceful fallback: reveal the PDF in Explorer and open default mail client via mailto:.
                let mailto = build_mailto_url(subject);
                let _ = std::process::Command::new("explorer.exe").arg(format!("/select,{}", pdf_path.display())).spawn();
                let _ = std::process::Command::new("cmd.exe").args(["/C", "start", "", &mailto]).spawn();
                Ok(HandoffOutcome::FallbackExplorerAndMailto(format!(
                    "Outlook desktop COM unavailable — opened mail draft and revealed {} in Explorer to attach.",
                    pdf_path.file_name().map_or_else(|| pdf_path.display().to_string(), |n| n.to_string_lossy().into_owned())
                )))
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = script;
        let mailto = build_mailto_url(subject);
        Ok(HandoffOutcome::FallbackExplorerAndMailto(format!(
            "Outlook COM handoff is Windows-only; attach {} manually ({mailto}).",
            pdf_path.display()
        )))
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn sanitize_temp_filename(doc_name: &str) -> String {
    let stem = default_subject_for_name(doc_name);
    let safe: String = stem
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            _ => c,
        })
        .take(100)
        .collect();
    let trimmed = safe.trim().trim_matches('.');
    let base = if trimmed.is_empty() { "Document" } else { trimmed };
    format!("{base}.pdf")
}

#[cfg(not(target_arch = "wasm32"))]
fn stage_temp_attachment(doc_name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join("PdfCraftEmail");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't prepare email temp folder: {e}"))?;
    let path = dir.join(sanitize_temp_filename(doc_name));
    crate::editing::write_atomically(&path.to_string_lossy(), bytes).map_err(|e| format!("Couldn't write temporary PDF attachment: {e}"))?;
    Ok(path)
}

/// Email the active open document via Outlook (using its on-disk path if saved and clean, or a
/// freshly written temporary copy in `%TEMP%\PdfCraftEmail\` when unsaved or modified).
pub fn email_active_pdf(app: &mut PdfCraftApp) -> Result<HandoffOutcome, String> {
    let Some((_, id)) = app.active_ids() else {
        let msg = "Open a PDF before emailing.".to_owned();
        app.notify(msg.clone());
        return Err(msg);
    };
    if !app.commit_typing_in(id) {
        return Err("Couldn't commit pending edits before emailing.".to_owned());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (doc_name, existing_clean_path) = {
            let Some(doc) = app.session.get(id) else {
                return Err("Active document is no longer open.".to_owned());
            };
            let clean = (!doc.dirty).then(|| doc.path.as_deref().map(PathBuf::from)).flatten().filter(|p| p.is_file());
            (doc.name.clone(), clean)
        };
        let attach_path = match existing_clean_path {
            Some(path) => path,
            None => {
                let bytes = app.session.save_bytes(id).map_err(|e| format!("Couldn't export PDF for email: {e}"))?;
                stage_temp_attachment(&doc_name, &bytes)?
            }
        };
        let subject = default_subject_for_name(&doc_name);
        let outcome = open_in_outlook_draft_with_fallback(&attach_path, &subject)?;
        match &outcome {
            HandoffOutcome::OutlookDraftOpened => app.notify(format!("Opened Outlook draft with {doc_name} attached.")),
            HandoffOutcome::FallbackExplorerAndMailto(notice) => app.notify(notice.clone()),
        }
        Ok(outcome)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let msg = "Direct Outlook handoff is available in the desktop app.".to_owned();
        app.notify(msg.clone());
        Err(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn powershell_quoting_neutralizes_spaces_quotes_dollar_signs_and_injection() {
        let hostile_path = PathBuf::from(r#"C:\Users\O'Brien\Docs\Q4 $100 $(calc.exe) "Final"; Remove-Item C:\* `n.pdf"#);
        let hostile_subject = "Invoice O'Brien $env:USERNAME; $(whoami) & \"urgent\"\r\nBcc: evil@example.com";

        let script = build_outlook_powershell_script(&hostile_path, hostile_subject).expect("script builds");

        // Uses Outlook COM and never Excel.
        assert!(script.contains("New-Object -ComObject Outlook.Application"));
        assert!(!script.to_ascii_lowercase().contains("excel"));

        // Single quotes in path and subject are doubled inside single-quoted literals.
        assert!(script.contains(r#"$pdfPath = 'C:\Users\O''Brien\Docs\Q4 $100 $(calc.exe) "Final"; Remove-Item C:\* `n.pdf'"#));
        assert!(script.contains("$subject = 'Invoice O''Brien $env:USERNAME; $(whoami) & \"urgent\" Bcc: evil@example.com'"));

        // Newlines in subject were stripped to spaces (no multi-line statement break possible).
        for line in script.lines() {
            if let Some(rhs) = line.strip_prefix("$subject = ") {
                assert!(rhs.starts_with('\'') && rhs.ends_with('\''));
                assert!(!rhs.contains('\r') && !rhs.contains('\n'));
            }
        }
    }

    #[test]
    fn powershell_quoting_handles_unicode_curly_quotes_safely() {
        let curly = "Client\u{2019}s $Contract.pdf";
        let quoted = ps_single_quote(curly);
        assert_eq!(quoted, "'Client' + [char]0x2019 + 's $Contract.pdf'");
        assert!(!quoted.contains('\u{2019}'), "PS 5.1 curly quote cannot terminate literal");
    }

    #[test]
    fn validate_pdf_path_rejects_empty_and_control_characters() {
        assert!(validate_pdf_path(Path::new("")).is_err());
        assert!(validate_pdf_path(Path::new("   ")).is_err());
        assert!(validate_pdf_path(Path::new("C:\\bad\npath.pdf")).is_err());
        assert!(validate_pdf_path(Path::new("C:\\bad\rpath.pdf")).is_err());
        assert!(validate_pdf_path(Path::new("C:\\bad\0path.pdf")).is_err());
        assert!(validate_pdf_path(Path::new(r"C:\Good Folder\Invoice #42.pdf")).is_ok());
    }

    #[test]
    fn encoded_command_is_valid_utf16le_base64_and_mailto_encodes_special_chars() {
        let script = build_outlook_powershell_script(Path::new(r"C:\Docs\Signed Copy.pdf"), "Signed & Ready: 100%").unwrap();
        let b64 = encode_powershell_command(&script);
        let decoded = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
        assert_eq!(decoded.len() % 2, 0);
        let u16s: Vec<u16> = decoded.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(String::from_utf16(&u16s).unwrap(), script);

        let mailto = build_mailto_url("Signed & Ready: 100%\r\nNext");
        assert_eq!(mailto, "mailto:?subject=Signed%20%26%20Ready%3A%20100%25%20Next");
    }

    #[test]
    fn default_subject_strips_pdf_extension() {
        assert_eq!(default_subject_for_name("Contract_2026.pdf"), "Contract_2026");
        assert_eq!(default_subject_for_name("REPORT.PDF"), "REPORT");
        assert_eq!(default_subject_for_name("   "), "PDF Document");
    }
}
