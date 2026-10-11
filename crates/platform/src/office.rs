//! Create a PDF ▸ from Office files (Word, Excel, PowerPoint, OpenDocument, RTF): converted by an
//! office suite already on this computer, run as an external process. LibreOffice (any platform)
//! is preferred; on Windows, Microsoft Office does it when LibreOffice isn't there.
//!
//! Microsoft Office is driven through its automation interface from a short PowerShell script
//! (the paths go in environment variables, never into the script). It only ever closes the
//! document it opened, and quits the application only when no other document is open in it, so
//! an Office window the user already has open is left alone.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Largest PDF read back from a converter.
const MAX_PDF: u64 = 1 << 30;

/// Which application opens a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Spreadsheet,
    Presentation,
}

/// The kind of Office file `path` is, by its extension.
pub fn kind(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "doc" | "docx" | "docm" | "dot" | "dotx" | "odt" | "ott" | "rtf" | "wpd" => Kind::Text,
        "xls" | "xlsx" | "xlsm" | "xlsb" | "ods" | "csv" => Kind::Spreadsheet,
        "ppt" | "pptx" | "pptm" | "pps" | "ppsx" | "odp" => Kind::Presentation,
        _ => return None,
    })
}

/// An office suite that converts to PDF.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Converter {
    /// LibreOffice's `soffice`.
    LibreOffice(PathBuf),
    /// Microsoft Word, Excel and PowerPoint (Windows).
    MicrosoftOffice,
}

impl Converter {
    pub fn name(&self) -> &'static str {
        match self {
            Converter::LibreOffice(_) => "LibreOffice",
            Converter::MicrosoftOffice => "Microsoft Office",
        }
    }
}

/// Where LibreOffice may be: `PDFCRAFT_SOFFICE`, the usual install folders, then the `PATH`.
fn soffice_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(p) = std::env::var_os("PDFCRAFT_SOFFICE") {
        out.push(PathBuf::from(p));
    }
    if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(dir) = std::env::var_os(var) {
                out.push(PathBuf::from(dir).join(r"LibreOffice\program\soffice.exe"));
            }
        }
    } else if cfg!(target_os = "macos") {
        out.push(PathBuf::from("/Applications/LibreOffice.app/Contents/MacOS/soffice"));
    } else {
        out.extend(
            [
                "/usr/bin/soffice",
                "/usr/local/bin/soffice",
                "/usr/lib/libreoffice/program/soffice",
                "/opt/libreoffice/program/soffice",
                "/usr/bin/libreoffice",
            ]
            .map(PathBuf::from),
        );
    }
    if let Some(path) = std::env::var_os("PATH") {
        let exe = if cfg!(windows) { "soffice.exe" } else { "soffice" };
        out.extend(std::env::split_paths(&path).map(|d| d.join(exe)));
    }
    out
}

/// Whether Microsoft Office's applications are registered (Windows).
fn microsoft_office() -> bool {
    if !cfg!(windows) {
        return false;
    }
    let roots = ["ProgramFiles", "ProgramFiles(x86)"].iter().filter_map(std::env::var_os).map(PathBuf::from).collect::<Vec<_>>();
    roots.iter().any(|r| {
        ["Microsoft Office\\root\\Office16\\WINWORD.EXE", "Microsoft Office\\Office16\\WINWORD.EXE", "Microsoft Office\\root\\Office15\\WINWORD.EXE"]
            .iter()
            .any(|p| r.join(p).is_file())
    })
}

/// The office suite to convert with, if any is installed.
pub fn converter() -> Option<Converter> {
    if let Some(p) = soffice_candidates().into_iter().find(|p| p.is_file()) {
        return Some(Converter::LibreOffice(p));
    }
    microsoft_office().then_some(Converter::MicrosoftOffice)
}

/// `path` without the `\\?\` prefix Windows gives canonical paths: office suites don't open
/// such paths. A UNC path (`\\?\UNC\server\share`) becomes `\\server\share`.
fn plain(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// A fresh, empty working folder for one conversion.
fn work_dir() -> Result<PathBuf, String> {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("pdfcraft-office-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

/// Run `cmd` to completion within `timeout`, killing it when it runs over. Its output is
/// discarded except stderr, which explains a failure.
fn run(mut cmd: Command, timeout: Duration) -> Result<(), String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no console flashes up.
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|e| format!("couldn't start the converter: {e}"))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let mut err = String::new();
                if let Some(mut e) = child.stderr.take() {
                    use std::io::Read;
                    let _ = e.by_ref().take(64 << 10).read_to_string(&mut err);
                }
                let err = err.lines().filter(|l| !l.trim().is_empty()).take(6).collect::<Vec<_>>().join(" ");
                return Err(if err.is_empty() { format!("the converter failed ({status})") } else { format!("the converter failed: {err}") });
            }
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("the conversion took longer than {} seconds and was stopped", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// The script that has Word, Excel or PowerPoint export `$env:PDFCRAFT_OFFICE_IN` as a PDF at
/// `$env:PDFCRAFT_OFFICE_OUT`, opening it read-only, closing only that document, and quitting
/// the application only when nothing else is open in it.
const MS_OFFICE_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$in = $env:PDFCRAFT_OFFICE_IN
$out = $env:PDFCRAFT_OFFICE_OUT
switch ($env:PDFCRAFT_OFFICE_APP) {
  'text' {
    $app = New-Object -ComObject Word.Application
    $app.DisplayAlerts = 0
    try {
      $doc = $app.Documents.Open($in, $false, $true, $false)
      if ($null -eq $doc) { throw "Word couldn't open the file" }
      try { $doc.ExportAsFixedFormat($out, 17) } finally { $doc.Close($false) }
    } finally { if ($app.Documents.Count -eq 0) { $app.Quit() } }
  }
  'spreadsheet' {
    $app = New-Object -ComObject Excel.Application
    $app.DisplayAlerts = $false
    try {
      $book = $app.Workbooks.Open($in, 0, $true)
      if ($null -eq $book) { throw "Excel couldn't open the file" }
      try { $book.ExportAsFixedFormat(0, $out) } finally { $book.Close($false) }
    } finally { if ($app.Workbooks.Count -eq 0) { $app.Quit() } }
  }
  'presentation' {
    $app = New-Object -ComObject PowerPoint.Application
    try {
      $deck = $app.Presentations.Open($in, -1, 0, 0)
      if ($null -eq $deck) { throw "PowerPoint couldn't open the file" }
      try { $deck.SaveAs($out, 32) } finally { $deck.Close() }
    } finally { if ($app.Presentations.Count -eq 0) { $app.Quit() } }
  }
}
"#;

/// Convert the Office file at `input` to PDF with the installed office suite, within `timeout`.
pub fn to_pdf(input: &Path, timeout: Duration) -> Result<Vec<u8>, String> {
    let kind = kind(input).ok_or_else(|| format!("{} isn't a Word, Excel, PowerPoint or OpenDocument file", input.display()))?;
    let input = plain(&input.canonicalize().map_err(|e| format!("{}: {e}", input.display()))?);
    let converter = converter().ok_or_else(|| "converting Office files needs LibreOffice or Microsoft Office installed".to_string())?;
    let dir = work_dir()?;
    let stem = input.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "document".into());
    let result = (|| {
        let out = match &converter {
            Converter::LibreOffice(soffice) => {
                let mut cmd = Command::new(soffice);
                // A private profile, so a LibreOffice window that is already open doesn't take
                // the job (or block it).
                let profile =
                    format!("-env:UserInstallation=file:///{}", dir.join("profile").to_string_lossy().replace('\\', "/").trim_start_matches('/'));
                cmd.arg(profile).args(["--headless", "--norestore", "--nologo", "--convert-to", "pdf", "--outdir"]).arg(&dir).arg(&input);
                run(cmd, timeout)?;
                dir.join(format!("{stem}.pdf"))
            }
            Converter::MicrosoftOffice => {
                let out = dir.join(format!("{stem}.pdf"));
                let app = match kind {
                    Kind::Text => "text",
                    Kind::Spreadsheet => "spreadsheet",
                    Kind::Presentation => "presentation",
                };
                let mut cmd = Command::new("powershell");
                cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", MS_OFFICE_SCRIPT])
                    .env("PDFCRAFT_OFFICE_IN", input.as_os_str())
                    .env("PDFCRAFT_OFFICE_OUT", out.as_os_str())
                    .env("PDFCRAFT_OFFICE_APP", app);
                run(cmd, timeout)?;
                out
            }
        };
        let meta = std::fs::metadata(&out).map_err(|_| format!("{} didn't write a PDF", converter.name()))?;
        if meta.len() > MAX_PDF {
            return Err("the converted PDF is too large".into());
        }
        let bytes = std::fs::read(&out).map_err(|e| e.to_string())?;
        if !bytes.starts_with(b"%PDF") {
            return Err(format!("{} didn't write a PDF", converter.name()));
        }
        Ok(bytes)
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn office_files_are_told_apart_by_extension() {
        assert_eq!(kind(Path::new("a.DOCX")), Some(Kind::Text));
        assert_eq!(kind(Path::new("b.ods")), Some(Kind::Spreadsheet));
        assert_eq!(kind(Path::new("c.pptx")), Some(Kind::Presentation));
        assert_eq!(kind(Path::new("d.pdf")), None);
        assert_eq!(kind(Path::new("noext")), None);
    }

    #[test]
    fn verbatim_windows_paths_are_made_plain() {
        assert_eq!(plain(Path::new(r"\\?\C:\Docs\a.docx")), PathBuf::from(r"C:\Docs\a.docx"));
        assert_eq!(plain(Path::new(r"\\?\UNC\srv\share\a.docx")), PathBuf::from(r"\\srv\share\a.docx"));
        assert_eq!(plain(Path::new("/home/a.docx")), PathBuf::from("/home/a.docx"));
    }

    #[test]
    fn non_office_files_are_refused_before_anything_runs() {
        let e = to_pdf(Path::new("picture.png"), Duration::from_secs(1)).unwrap_err();
        assert!(e.contains("isn't a Word"), "{e}");
    }

    #[test]
    fn a_converter_that_runs_over_is_stopped() {
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("powershell");
            c.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"]);
            c
        } else {
            let mut c = Command::new("sleep");
            c.arg("30");
            c
        };
        cmd.env("PDFCRAFT_TEST", "1");
        let started = Instant::now();
        let e = run(cmd, Duration::from_millis(500)).unwrap_err();
        assert!(e.contains("stopped") && started.elapsed() < Duration::from_secs(10), "{e}");
    }
}
