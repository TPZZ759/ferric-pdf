//! System print spooler supplied by craft-print. PDF composition and permission checks
//! stay in PdfCraft; these adapters retain the application's print-error surface.

use std::borrow::Cow;

pub use craft_print::{
    Duplex, HANDLED_OPTIONS, HAS_PRINTER_PREFERENCES, Job, Printer, PrinterOption, Scaling, lp_args, lpstat_command, parse_lpoptions, parse_lpstat,
    parse_lpstat_e, parse_ppd, parse_windows_printers, ppd_text, printers, printers_parsed,
};

use crate::Orientation;

/// Standard paper-size matching tolerance in PDF points (matches CUPS `_ppdCacheGetPageSize`).
pub const PAPER_MATCH_TOLERANCE_PT: f64 = 5.0;

/// A paper stock advertised by a printer driver or PPD.
#[derive(Clone, Debug, PartialEq)]
pub struct PaperMedia {
    /// Human-readable display label (e.g. `"A4"`, `"4 x 6 in"`, `"Letter (Borderless)"`).
    pub name: String,
    /// Driver/spooler media keyword (e.g. `"A4"`, `"na_letter_8.5x11in"`, `"Letter.Fullbleed"`).
    pub keyword: String,
    /// Portrait dimensions `(width, height)` in PDF points (`1 pt = 1/72 in`).
    pub size_pt: (f64, f64),
    /// Whether this stock is the printer's default paper.
    pub is_default: bool,
}

/// Match a page or sheet size `(w, h)` (points, orientation-independent) against driver `candidates`
/// within `tolerance_pt` on each axis.
///
/// Picks the closest candidate by Chebyshev distance; ties prefer the driver's default stock.
pub fn match_paper_size(size_pt: (f64, f64), candidates: &[PaperMedia], tolerance_pt: f64) -> Option<usize> {
    if !(size_pt.0.is_finite() && size_pt.1.is_finite() && size_pt.0 > 0.0 && size_pt.1 > 0.0 && tolerance_pt.is_finite() && tolerance_pt >= 0.0) {
        return None;
    }
    let target = (size_pt.0.min(size_pt.1), size_pt.0.max(size_pt.1));
    let mut best: Option<(usize, f64, bool)> = None;
    for (idx, media) in candidates.iter().enumerate() {
        let (mw, mh) = media.size_pt;
        if !(mw.is_finite() && mh.is_finite() && mw > 0.0 && mh > 0.0) {
            continue;
        }
        let cand = (mw.min(mh), mw.max(mh));
        let dx = (cand.0 - target.0).abs();
        let dy = (cand.1 - target.1).abs();
        if dx > tolerance_pt || dy > tolerance_pt {
            continue;
        }
        let dist = dx.max(dy);
        let better = match best {
            None => true,
            Some((_, best_dist, best_default)) => {
                if (dist - best_dist).abs() <= 1e-4 {
                    media.is_default && !best_default
                } else {
                    dist < best_dist
                }
            }
        };
        if better {
            best = Some((idx, dist, media.is_default));
        }
    }
    best.map(|(idx, _, _)| idx)
}

/// Parse a paper size specification into portrait PDF points `(width, height)`.
///
/// Accepts standard paper names (`"A4"`, `"US Letter"`, `"Legal"`, `"Folio"`, `"F4"`, `"4x6"`),
/// CUPS custom tokens (`"w288h432"`), PWG self-describing media names (`"iso_a4_210x297mm"`,
/// `"na_letter_8.5x11in"`), and explicit dimensions (`"210x297mm"`, `"8.5x11in"`, `"612x792pt"`).
pub fn parse_paper_dimensions(spec: &str) -> Option<(f64, f64)> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let named: Option<(f64, f64)> = match lower.as_str() {
        "letter" | "us letter" | "na-letter" => Some((612.0, 792.0)),
        "legal" | "us legal" | "na-legal" => Some((612.0, 1008.0)),
        "tabloid" | "ledger" | "ansi b" => Some((792.0, 1224.0)),
        "a0" => Some((2383.94, 3370.39)),
        "a1" => Some((1683.78, 2383.94)),
        "a2" => Some((1190.55, 1683.78)),
        "a3" => Some((841.89, 1190.55)),
        "a4" => Some((595.28, 841.89)),
        "a5" => Some((419.53, 595.28)),
        "a6" => Some((297.64, 419.53)),
        "b5" | "iso b5" => Some((498.90, 708.66)),
        "folio" | "f4" => Some((595.28, 935.43)),
        "executive" => Some((522.0, 756.0)),
        "4x6" | "4 x 6" | "4x6in" => Some((288.0, 432.0)),
        "5x7" | "5 x 7" | "5x7in" => Some((360.0, 504.0)),
        _ => None,
    };
    if let Some((w, h)) = named {
        return Some((w.min(h), w.max(h)));
    }
    // CUPS custom `w<pt>h<pt>` syntax (e.g. `w612h792`).
    if let Some(rest) = lower.strip_prefix('w')
        && let Some((w_str, h_str)) = rest.split_once('h')
        && let (Ok(w), Ok(h)) = (w_str.parse::<f64>(), h_str.parse::<f64>())
        && w.is_finite()
        && h.is_finite()
        && w >= 36.0
        && h >= 36.0
    {
        return Some((w.min(h), w.max(h)));
    }
    // PWG self-describing token: `<class>_<name>_<W>x<H><mm|in>` -> take the last `_` segment.
    let dim_part = lower.rsplit('_').next().unwrap_or(lower.as_str()).trim();
    let (body, factor) = if let Some(s) = dim_part.strip_suffix("mm") {
        (s, 72.0 / 25.4)
    } else if let Some(s) = dim_part.strip_suffix("cm") {
        (s, 72.0 / 2.54)
    } else if let Some(s) = dim_part.strip_suffix("in") {
        (s, 72.0)
    } else if let Some(s) = dim_part.strip_suffix("pt") {
        (s, 1.0)
    } else {
        return None;
    };
    let (w_str, h_str) = body.split_once('x')?;
    let (w, h) = (w_str.trim().parse::<f64>().ok()?, h_str.trim().parse::<f64>().ok()?);
    if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
        return None;
    }
    let (w_pt, h_pt) = (w * factor, h * factor);
    if w_pt < 36.0 || h_pt < 36.0 || w_pt > 14_400.0 || h_pt > 14_400.0 {
        return None;
    }
    Some((w_pt.min(h_pt), w_pt.max(h_pt)))
}

/// Resolve [`Orientation::Auto`] against a concrete page size `(w, h)` so downstream drivers
/// receive an explicit `Portrait` or `Landscape` orientation.
pub fn resolve_sheet_orientation(orientation: Orientation, page_size_pt: (f64, f64)) -> Orientation {
    match orientation {
        Orientation::Portrait => Orientation::Portrait,
        Orientation::Landscape => Orientation::Landscape,
        Orientation::Auto => {
            if page_size_pt.0.is_finite() && page_size_pt.1.is_finite() && page_size_pt.0 > page_size_pt.1 {
                Orientation::Landscape
            } else {
                Orientation::Portrait
            }
        }
    }
}

/// Normalize duplex selection against a printer's reported two-sided capability.
///
/// Clears duplex to [`Duplex::Off`] when the printer explicitly reports simplex-only
/// (`two_sided == Some(false)`), preventing driver rejection or silent fallback bugs.
pub fn normalize_duplex(duplex: Option<Duplex>, printer: Option<&Printer>) -> Option<Duplex> {
    if printer.and_then(|p| p.two_sided) == Some(false) {
        return Some(Duplex::Off);
    }
    duplex
}

fn is_valid_option_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 128 && token.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'=' | b'"' | b'\'' | b'\\' | b';'))
}

/// Normalize a [`Job`] before submitting to the system spooler:
/// - clamps `copies >= 1`;
/// - downgrades duplex to `Off` if the selected printer reports `two_sided == Some(false)`;
/// - trims empty printer names to `None` and defaults blank job titles;
/// - drops malformed/handled duplicate driver options, keeping the last valid value per key;
/// - optionally appends a normalized `orientation-requested` option when non-CUPS handled keys
///   do not conflict and `orientation` resolves cleanly (only when `add_orientation_option` is true).
pub fn normalize_job(job: &Job, printer: Option<&Printer>, orientation: Orientation, sheet_size_pt: Option<(f64, f64)>) -> Job {
    let mut normalized = job.clone();
    normalized.copies = normalized.copies.max(1);
    normalized.printer = normalized.printer.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    if normalized.title.trim().is_empty() {
        normalized.title = "Document".to_string();
    }
    normalized.duplex = normalize_duplex(normalized.duplex, printer);

    // Deduplicate and sanitize driver options, preserving last valid entry per key and excluding
    // options already controlled directly by `Job` fields.
    let mut deduped: Vec<(String, String)> = Vec::with_capacity(normalized.options.len());
    for (k, v) in normalized.options {
        let (k, v) = (k.trim(), v.trim());
        if !is_valid_option_token(k) || !is_valid_option_token(v) {
            continue;
        }
        if HANDLED_OPTIONS.iter().any(|handled| handled.eq_ignore_ascii_case(k)) {
            continue;
        }
        if let Some(slot) = deduped.iter_mut().find(|(ek, _)| ek.eq_ignore_ascii_case(k)) {
            slot.1 = v.to_owned();
        } else {
            deduped.push((k.to_owned(), v.to_owned()));
        }
    }
    normalized.options = deduped;

    // Resolve sheet orientation (ensures callers always inspect deterministic portrait/landscape).
    if let Some(size) = sheet_size_pt {
        let _resolved = resolve_sheet_orientation(orientation, size);
    }

    normalized
}

/// Score how well a printer `name` matches a user search `query` (case-insensitive).
///
/// Higher scores indicate stronger matches:
/// - exact match > prefix > word-boundary substring > substring > multi-token match > fuzzy subsequence.
/// Returns `None` when the printer does not match `query`.
pub fn match_printer_score(name: &str, query: &str) -> Option<u32> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Some(1);
    }
    let hay = name.to_ascii_lowercase();
    if hay == q {
        return Some(1000);
    }
    if hay.starts_with(&q) {
        return Some(850_u32.saturating_sub((hay.len().saturating_sub(q.len())).min(100) as u32));
    }
    if let Some(pos) = hay.find(&q) {
        let word_boundary = pos == 0 || !hay.as_bytes()[pos - 1].is_ascii_alphanumeric();
        let base = if word_boundary { 700 } else { 550 };
        return Some(base - (pos.min(150) as u32));
    }
    // Multi-word AND substring match (e.g. "hp 400" matches "HP LaserJet 400 (Copy 2)").
    let tokens: Vec<&str> = q.split_whitespace().collect();
    if tokens.len() > 1 && tokens.iter().all(|tok| hay.contains(tok)) {
        let total_pos: usize = tokens.iter().filter_map(|tok| hay.find(tok)).sum();
        return Some(450_u32.saturating_sub((total_pos.min(150)) as u32));
    }
    // Ordered fuzzy subsequence match across non-whitespace query characters.
    let q_chars: Vec<char> = q.chars().filter(|c| !c.is_whitespace()).collect();
    if q_chars.is_empty() {
        return Some(1);
    }
    let h_chars: Vec<char> = hay.chars().collect();
    let mut qi = 0_usize;
    let mut score = 200_u32;
    let mut prev_match: Option<usize> = None;
    for (hi, &hc) in h_chars.iter().enumerate() {
        if qi < q_chars.len() && hc == q_chars[qi] {
            if prev_match == Some(hi.saturating_sub(1)) {
                score = score.saturating_add(15);
            }
            if hi == 0 || !h_chars[hi - 1].is_alphanumeric() {
                score = score.saturating_add(20);
            }
            prev_match = Some(hi);
            qi += 1;
        }
    }
    if qi == q_chars.len() {
        let penalty = (h_chars.len().saturating_sub(q_chars.len())).min(100) as u32;
        Some(score.saturating_sub(penalty).max(1))
    } else {
        None
    }
}

/// Filter and rank a list of printers for a searchable Print dialog picker.
///
/// Empty queries return all printers in their original order. Non-empty queries filter by
/// case-insensitive substring, multi-token, and fuzzy subsequence matching, ranked by best match
/// score (with default printers breaking ties first).
pub fn filter_printers<'a>(printers: &'a [Printer], query: &str) -> Vec<&'a Printer> {
    if query.trim().is_empty() {
        return printers.iter().collect();
    }
    let mut scored: Vec<(u32, bool, usize, &'a Printer)> = printers
        .iter()
        .enumerate()
        .filter_map(|(idx, printer)| match_printer_score(&printer.name, query).map(|score| (score, printer.default, idx, printer)))
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)).then_with(|| a.2.cmp(&b.2)));
    scored.into_iter().map(|(_, _, _, p)| p).collect()
}

/// Prepare PDF bytes for the system spooler.
///
/// When `rename_fonts` is `true` (Windows), embedded TrueType/OpenType font programs are isolated
/// under unique `PdfCraftPrint<n>` names so Windows Direct2D/XPS never maps subset glyph IDs to
/// installed system fonts. Falls back to the original bytes if isolation is unnecessary or fails.
pub fn spooled_pdf(pdf: &[u8], rename_fonts: bool) -> Cow<'_, [u8]> {
    if !rename_fonts {
        return Cow::Borrowed(pdf);
    }
    match crate::font_names::isolate_embedded_fonts(pdf) {
        Ok(Some(renamed)) => Cow::Owned(renamed),
        Ok(None) | Err(_) => Cow::Borrowed(pdf),
    }
}

/// The driver's job options for a printer (CUPS: its PPD, with the queue's current defaults);
/// empty when it has none or on other platforms. Reads files and runs `lpoptions`, so call it
/// when the user asks, not every frame.
pub fn printer_options(printer: &str) -> Vec<PrinterOption> {
    #[cfg(all(unix, not(target_arch = "wasm32")))]
    {
        printer_options_via(printer, std::path::Path::new("/etc/cups/ppd"), std::process::Command::new("lpoptions"))
    }
    #[cfg(not(all(unix, not(target_arch = "wasm32"))))]
    {
        craft_print::printer_options(printer)
    }
}

/// Read a destination's options with the PPD directory and command supplied, so tests need
/// neither a system queue nor a physical printer. CUPS instances share their queue's PPD but
/// have their own defaults, queried with the complete `queue/instance` destination.
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub(crate) fn printer_options_via(printer: &str, ppd_dir: &std::path::Path, mut lpoptions: std::process::Command) -> Vec<PrinterOption> {
    let (queue, instance) = printer.split_once('/').map_or((printer, None), |(q, i)| (q, Some(i)));
    // Retain the conservative name checks, applied to each component. Neither component is
    // a path: reject dot components, backslashes and any additional separator before I/O.
    let valid = |name: &str| {
        !name.is_empty()
            && name.len() <= 64
            && !matches!(name, "." | "..")
            && name.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'/' | b'\\' | b':' | b'=' | b'"'))
    };
    if !valid(queue) || instance.is_some_and(|name| !valid(name)) {
        return Vec::new();
    }
    const PPD_CAP: u64 = 16 << 20;
    let ppd = std::fs::File::open(ppd_dir.join(format!("{queue}.ppd"))).ok().and_then(|f| {
        use std::io::Read as _;
        let mut bytes = Vec::new();
        f.take(PPD_CAP).read_to_end(&mut bytes).ok().map(|_| bytes)
    });
    let mut options = ppd.map(|b| parse_ppd(&ppd_text(&b))).unwrap_or_default();
    let current = lpoptions.args(["-p", printer, "-l"]).output().map(|o| parse_lpoptions(&String::from_utf8_lossy(&o.stdout))).unwrap_or_default();
    for (key, value) in current {
        if let Some(o) = options.iter_mut().find(|o| o.key == key)
            && o.choices.iter().any(|(c, _)| *c == value)
        {
            o.default = value;
        }
    }
    options
}

pub fn submit(pdf: &[u8], job: &Job) -> Result<String, crate::PrintError> {
    let prepared = spooled_pdf(pdf, crate::font_names::RENAME_FOR_SPOOLER);
    let normalized = normalize_job(job, None, Orientation::Auto, None);
    craft_print::submit(&prepared, &normalized).map_err(|e| crate::PrintError::Spool(e.to_string()))
}

pub fn open_printer_preferences(printer: &str) -> Result<(), crate::PrintError> {
    craft_print::open_printer_preferences(printer).map_err(|e| crate::PrintError::Spool(e.to_string()))
}
