//! Search & Redact patterns (Acrobat's Find Text ▸ Patterns + Australian & custom rules):
//! phone numbers (international + Australian mobile/landline), email addresses, credit card
//! numbers (with Luhn validation), Australian ABN/ACN (ATO mod-89 & ASIC mod-10), Australian TFN
//! (ATO mod-11), US Social Security numbers, dates, Australian BSB & account numbers, plus
//! literal search and a ReDoS-safe linear-time custom regex engine.

use std::ops::Range;

/// Built-in smart redaction presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pattern {
    Phone,
    Email,
    CreditCard,
    AustralianAbnAcn,
    AustralianTfn,
    Ssn,
    Date,
    BsbAccount,
}

pub const PATTERNS: [Pattern; 8] = [
    Pattern::Phone,
    Pattern::Email,
    Pattern::CreditCard,
    Pattern::AustralianAbnAcn,
    Pattern::AustralianTfn,
    Pattern::Ssn,
    Pattern::Date,
    Pattern::BsbAccount,
];

impl Pattern {
    /// Alias for US Social Security Numbers ([`Pattern::Ssn`]).
    pub const US_SSN: Pattern = Pattern::Ssn;

    pub fn label(self) -> &'static str {
        match self {
            Pattern::Phone => "Phone Numbers",
            Pattern::Email => "Email Addresses",
            Pattern::CreditCard => "Credit Cards",
            Pattern::AustralianAbnAcn => "Australian ABN / ACN",
            Pattern::AustralianTfn => "Australian Tax File Numbers",
            Pattern::Ssn => "Social Security Numbers",
            Pattern::Date => "Dates",
            Pattern::BsbAccount => "Australian BSB & Account Numbers",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Pattern::Phone => "phone",
            Pattern::Email => "email",
            Pattern::CreditCard => "credit-card",
            Pattern::AustralianAbnAcn => "au-abn-acn",
            Pattern::AustralianTfn => "au-tfn",
            Pattern::Ssn => "ssn",
            Pattern::Date => "date",
            Pattern::BsbAccount => "bsb-account",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        let lower = id.trim().to_ascii_lowercase();
        if let Some(p) = PATTERNS.into_iter().find(|p| p.id() == lower) {
            return Some(p);
        }
        match lower.as_str() {
            "us-ssn" | "us_ssn" => Some(Pattern::Ssn),
            "abn" | "acn" | "abn-acn" | "au-abn" | "australian-abn-acn" => Some(Pattern::AustralianAbnAcn),
            "tfn" | "australian-tfn" => Some(Pattern::AustralianTfn),
            "bsb" | "au-bsb" | "bsb-account-number" => Some(Pattern::BsbAccount),
            _ => None,
        }
    }
}

/// A search or verification target applied during redaction: either a built-in smart preset,
/// a literal text query, or a custom regular expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RedactionTarget {
    Preset(Pattern),
    Literal { query: String, case_sensitive: bool, whole_words: bool },
    CustomRegex(String),
}

impl RedactionTarget {
    /// Human-readable description of this target for receipts and diagnostics.
    pub fn describe(&self) -> String {
        match self {
            Self::Preset(p) => format!("preset:{}", p.id()),
            Self::Literal { query, .. } => format!("literal:{query:?}"),
            Self::CustomRegex(rx) => format!("regex:{rx:?}"),
        }
    }
}

/// Error returned when a custom regular expression is invalid or exceeds safety bounds.
#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum PatternError {
    #[error("invalid custom regex: {0}")]
    InvalidRegex(String),
}

fn digit(c: Option<&char>) -> bool {
    c.is_some_and(char::is_ascii_digit)
}

fn word(c: Option<&char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric())
}

/// Digits and the separators allowed between them, from `start`: (end, digit count).
fn digit_run(s: &[char], start: usize, seps: &[char], max_len: usize) -> (usize, usize) {
    let (mut i, mut n) = (start, 0);
    while i < s.len() && i - start < max_len {
        let c = s[i];
        if c.is_ascii_digit() {
            n += 1;
        } else if !(seps.contains(&c) && (digit(s.get(i + 1)) || s.get(i + 1) == Some(&'(')) || (c == '(' || c == ')') && seps.contains(&c)) {
            break;
        }
        i += 1;
    }
    // Never end on a separator.
    while i > start && !s[i - 1].is_ascii_digit() {
        i -= 1;
    }
    (i, n)
}

fn phone(s: &[char], i: usize) -> Option<usize> {
    let start_ok = s[i] == '+' && digit(s.get(i + 1)) || s[i] == '(' && digit(s.get(i + 1)) || s[i].is_ascii_digit();
    if !start_ok || word(i.checked_sub(1).and_then(|p| s.get(p))) || s.get(i.wrapping_sub(1)) == Some(&'+') {
        return None;
    }
    let plus = s[i] == '+';
    let first = if plus { i + 1 } else { i };
    let (end, n) = digit_run(s, first, &[' ', '-', '.', '(', ')'], 28);
    let run = s.get(first..end)?;
    let seps = run.iter().filter(|c| !c.is_ascii_digit()).count();
    // Always grouped by at least one separator, so plain numbers never match.
    if seps == 0 || digit(s.get(end)) {
        return None;
    }
    let ok = if plus {
        // E.164: a `+` country code and up to 15 digits in all ("+49 2151 123456", "+61 412 345 678").
        (8..=15).contains(&n)
    } else {
        // North American & Australian 10-digit formats: "(555) 123-4567", "0412 345 678", "(02) 9876 5432", "1300 123 456".
        let ten_or_eleven = (10..=11).contains(&n) && date(s, i).is_none();
        // National with a trunk 0 and 6–14 more digits ("0211 123456", "01 23 45 67 89", "02 9876 5432").
        // The first group needs two digits so decimals ("0.1234567") don't match, and
        // day-first dates ("01.10.2026") are left to the date pattern.
        let mut digits = run.iter().skip_while(|c| !c.is_ascii_digit());
        let trunk_zero = digits.clone().next() == Some(&'0');
        let lead = digits.by_ref().take_while(|c| c.is_ascii_digit()).count();
        let trunk = trunk_zero && (7..=15).contains(&n) && lead >= 2 && date(s, i).is_none();
        ten_or_eleven || trunk
    };
    ok.then_some(end - i)
}

/// Scripts written without spaces between words (Chinese, Japanese, Korean, Thai, …): text in
/// them often runs straight into an address, so their letters never count as part of one.
fn spaceless(c: char) -> bool {
    matches!(
        u32::from(c),
        0x0E00..=0x0EFF | 0x1000..=0x109F | 0x1100..=0x11FF | 0x1780..=0x17FF | 0x2E80..=0x9FFF | 0xA960..=0xA97F | 0xAC00..=0xD7FF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF
    )
}

/// A letter or digit of an address: ASCII, or of any script written with spaces, so
/// internationalized addresses (RFC 6531, IDN) such as "ayşe@örnek.com.tr" match.
fn address_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c.is_alphanumeric() && !spaceless(c)
}

fn email(s: &[char], i: usize) -> Option<usize> {
    let local = |c: &char| address_char(*c) || "._%+-".contains(*c);
    if !address_char(s[i]) || i.checked_sub(1).and_then(|p| s.get(p)).is_some_and(local) {
        return None;
    }
    let mut j = i;
    while j < s.len() && local(&s[j]) {
        j += 1;
    }
    if s.get(j) != Some(&'@') {
        return None;
    }
    let d0 = j + 1;
    let mut k = d0;
    while k < s.len() && (address_char(s[k]) || s[k] == '-' || s[k] == '.' && s.get(k + 1).is_some_and(|c| address_char(*c))) {
        k += 1;
    }
    let domain: String = s[d0..k].iter().collect();
    let tld = domain.rsplit('.').next().unwrap_or("");
    (domain.contains('.') && tld.chars().count() >= 2 && tld.chars().all(char::is_alphabetic)).then_some(k - i)
}

/// Validate a sequence of decimal digits with the Luhn checksum (ISO/IEC 7812-1).
pub fn is_valid_luhn(digits: &[u32]) -> bool {
    if digits.len() < 2 || digits.iter().any(|&d| d > 9) || digits.iter().all(|&d| d == 0) {
        return false;
    }
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(k, d)| {
            if k % 2 == 1 {
                let x = d * 2;
                if x > 9 { x - 9 } else { x }
            } else {
                *d
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

fn credit_card(s: &[char], i: usize) -> Option<usize> {
    if !s[i].is_ascii_digit() || digit(i.checked_sub(1).and_then(|p| s.get(p))) {
        return None;
    }
    let (end, n) = digit_run(s, i, &[' ', '-'], 23);
    if !(13..=19).contains(&n) || digit(s.get(end)) {
        return None;
    }
    let digits: Vec<u32> = s[i..end].iter().filter_map(|c| c.to_digit(10)).collect();
    if digits.first().copied().unwrap_or(0) == 0 {
        return None;
    }
    is_valid_luhn(&digits).then_some(end - i)
}

/// Validate an 11-digit Australian Business Number (ABN) using the official ATO modulus-89 check.
///
/// Algorithm: subtract 1 from the first digit (must be 1..=9), multiply each digit by
/// `[10, 1, 3, 5, 7, 9, 11, 13, 15, 17, 19]`, sum, and verify `sum % 89 == 0`.
pub fn is_valid_abn(digits: &[u32]) -> bool {
    const WEIGHTS: [u32; 11] = [10, 1, 3, 5, 7, 9, 11, 13, 15, 17, 19];
    if digits.len() != 11 || digits[0] == 0 || digits.iter().any(|&d| d > 9) {
        return false;
    }
    let sum: u32 = digits
        .iter()
        .enumerate()
        .map(|(idx, &d)| {
            let adjusted = if idx == 0 { d - 1 } else { d };
            adjusted * WEIGHTS[idx]
        })
        .sum();
    sum.is_multiple_of(89)
}

/// Validate a 9-digit Australian Company Number (ACN) using the official ASIC modulus-10 check.
///
/// Algorithm: multiply the first 8 digits by `[8, 7, 6, 5, 4, 3, 2, 1]`, compute
/// `check = (10 - (sum % 10)) % 10`, and verify `check == digits[8]`.
pub fn is_valid_acn(digits: &[u32]) -> bool {
    const WEIGHTS: [u32; 8] = [8, 7, 6, 5, 4, 3, 2, 1];
    if digits.len() != 9 || digits.iter().any(|&d| d > 9) || digits.iter().all(|&d| d == 0) {
        return false;
    }
    let sum: u32 = digits[..8].iter().zip(WEIGHTS).map(|(&d, w)| d * w).sum();
    let expected = (10 - (sum % 10)) % 10;
    digits[8] == expected
}

/// Validate an 8- or 9-digit Australian Tax File Number (TFN) using the official ATO modulus-11 check.
pub fn is_valid_tfn(digits: &[u32]) -> bool {
    if digits.iter().any(|&d| d > 9) || digits.iter().all(|&d| d == 0) {
        return false;
    }
    match digits.len() {
        9 => {
            const W9: [u32; 9] = [1, 4, 3, 7, 5, 8, 6, 9, 10];
            let sum: u32 = digits.iter().zip(W9).map(|(&d, w)| d * w).sum();
            sum.is_multiple_of(11)
        }
        8 => {
            const W8: [u32; 8] = [10, 7, 8, 4, 6, 3, 5, 1];
            let sum: u32 = digits.iter().zip(W8).map(|(&d, w)| d * w).sum();
            sum.is_multiple_of(11)
        }
        _ => false,
    }
}

/// Collect digit-group lengths (e.g. `"51 824 753 556"` -> `[2, 3, 3, 3]`) for a span of digits and separators.
fn group_lengths(slice: &[char]) -> Vec<usize> {
    let mut groups = Vec::new();
    let mut cur = 0_usize;
    for &c in slice {
        if c.is_ascii_digit() {
            cur += 1;
        } else if cur > 0 {
            groups.push(cur);
            cur = 0;
        }
    }
    if cur > 0 {
        groups.push(cur);
    }
    groups
}

fn australian_abn_acn(s: &[char], i: usize) -> Option<usize> {
    if !s[i].is_ascii_digit() || word(i.checked_sub(1).and_then(|p| s.get(p))) {
        return None;
    }
    // Reject numbers prefixed by `+` (international phone numbers).
    if i.checked_sub(1).and_then(|p| s.get(p)) == Some(&'+') {
        return None;
    }
    let (end, n) = digit_run(s, i, &[' ', '-'], 15);
    if word(s.get(end)) {
        return None;
    }
    let span = s.get(i..end)?;
    let digits: Vec<u32> = span.iter().filter_map(|c| c.to_digit(10)).collect();
    let groups = group_lengths(span);
    // 11-digit ABN: `XX XXX XXX XXX` (spaces/hyphens) or unseparated `XXXXXXXXXXX`.
    if n == 11 && (groups == [11] || groups == [2, 3, 3, 3]) && is_valid_abn(&digits) {
        return Some(end - i);
    }
    // 9-digit ACN: `XXX XXX XXX` (spaces/hyphens) or unseparated `XXXXXXXXX`.
    if n == 9 && (groups == [9] || groups == [3, 3, 3]) && is_valid_acn(&digits) {
        return Some(end - i);
    }
    None
}

fn australian_tfn(s: &[char], i: usize) -> Option<usize> {
    if !s[i].is_ascii_digit() || word(i.checked_sub(1).and_then(|p| s.get(p))) {
        return None;
    }
    let (end, n) = digit_run(s, i, &[' ', '-'], 13);
    if word(s.get(end)) {
        return None;
    }
    let span = s.get(i..end)?;
    let digits: Vec<u32> = span.iter().filter_map(|c| c.to_digit(10)).collect();
    let groups = group_lengths(span);
    // 9-digit TFN: `XXX XXX XXX`, `XXX-XXX-XXX`, or unseparated 9 digits.
    if n == 9 && (groups == [9] || groups == [3, 3, 3]) && is_valid_tfn(&digits) {
        return Some(end - i);
    }
    // 8-digit legacy TFN: require standard grouping (`XXX XXX XX` or `XX XXX XXX`) to avoid dates/IDs.
    if n == 8 && (groups == [3, 3, 2] || groups == [2, 3, 3]) && is_valid_tfn(&digits) {
        return Some(end - i);
    }
    None
}

fn match_ascii_keyword_ci(s: &[char], i: usize, kw: &str) -> Option<usize> {
    let mut k = i;
    for expected in kw.chars() {
        let actual = s.get(k)?.to_ascii_lowercase();
        if actual != expected {
            return None;
        }
        k += 1;
    }
    if word(s.get(k)) {
        return None;
    }
    Some(k)
}

fn skip_label_sep(s: &[char], mut k: usize) -> usize {
    while let Some(&c) = s.get(k) {
        if matches!(c, ' ' | '\t' | ':' | '#' | '.' | '/' | ',') {
            k += 1;
        } else {
            break;
        }
    }
    k
}

fn parse_account_after(s: &[char], start: usize) -> Option<usize> {
    let mut k = start;
    // Skip separator tokens between BSB and account number.
    let mut saw_sep = false;
    while let Some(&c) = s.get(k) {
        if matches!(c, ' ' | '\t' | ',' | '/' | ';' | '|') {
            saw_sep = true;
            k += 1;
        } else {
            break;
        }
    }
    if !saw_sep {
        return None;
    }
    // Optional account label: "Account", "Acct", "Acc", optionally followed by "No"/"Number".
    let mut labelled = false;
    for kw in ["account", "acct", "acc"] {
        if let Some(after) = match_ascii_keyword_ci(s, k, kw) {
            labelled = true;
            k = skip_label_sep(s, after);
            for sub in ["number", "no"] {
                if let Some(after_sub) = match_ascii_keyword_ci(s, k, sub) {
                    k = skip_label_sep(s, after_sub);
                    break;
                }
            }
            break;
        }
    }
    if !digit(s.get(k)) {
        return None;
    }
    let (end, n) = digit_run(s, k, &[' ', '-'], 14);
    if word(s.get(end)) {
        return None;
    }
    // Australian bank account numbers are typically 6–10 digits (5–10 when explicitly labelled).
    let min_digits = if labelled { 5 } else { 6 };
    if (min_digits..=10).contains(&n) { Some(end) } else { None }
}

fn bsb_account(s: &[char], i: usize) -> Option<usize> {
    if word(i.checked_sub(1).and_then(|p| s.get(p))) {
        return None;
    }
    // Form 1: explicitly labelled `BSB[:] DDD-DDD` / `BSB DDD DDD` / `BSB DDDDDD` (+ optional account number).
    if let Some(after_bsb) = match_ascii_keyword_ci(s, i, "bsb") {
        let mut k = skip_label_sep(s, after_bsb);
        for sub in ["number", "no"] {
            if let Some(after_sub) = match_ascii_keyword_ci(s, k, sub) {
                k = skip_label_sep(s, after_sub);
                break;
            }
        }
        if digit(s.get(k)) {
            let (bsb_end, n) = digit_run(s, k, &['-', ' '], 7);
            let span = s.get(k..bsb_end)?;
            let groups = group_lengths(span);
            if n == 6 && (groups == [3, 3] || groups == [6]) && !word(s.get(bsb_end)) {
                let final_end = parse_account_after(s, bsb_end).unwrap_or(bsb_end);
                return Some(final_end - i);
            }
        }
        return None;
    }
    // Form 2: standalone Australian BSB `DDD-DDD` (not `00x-xxx`, not part of SSN/phone), plus optional account number.
    let g3 = |from: usize| (from..from + 3).all(|k| digit(s.get(k)));
    if g3(i) && s.get(i + 3) == Some(&'-') && g3(i + 4) && !word(s.get(i + 7)) {
        // Reject when part of a longer hyphenated number like `123-456-7890` or preceded by `-`.
        if i.checked_sub(1).and_then(|p| s.get(p)) == Some(&'-') || s.get(i + 7) == Some(&'-') {
            return None;
        }
        // Australian BSB bank prefix (first two digits) is 01..=99 (never 00).
        if s[i] == '0' && s[i + 1] == '0' {
            return None;
        }
        let bsb_end = i + 7;
        let final_end = parse_account_after(s, bsb_end).unwrap_or(bsb_end);
        return Some(final_end - i);
    }
    None
}

fn ssn(s: &[char], i: usize) -> Option<usize> {
    if digit(i.checked_sub(1).and_then(|p| s.get(p))) {
        return None;
    }
    let g = |from: usize, n: usize| (from..from + n).all(|k| digit(s.get(k)));
    let sep = |k: usize| matches!(s.get(k), Some('-' | ' '));
    if !(g(i, 3) && sep(i + 3) && g(i + 4, 2) && sep(i + 6) && g(i + 7, 4)) || digit(s.get(i + 11)) {
        return None;
    }
    let area: String = s[i..i + 3].iter().collect();
    (area != "000" && area != "666" && !area.starts_with('9')).then_some(11)
}

/// Month names the date pattern knows: English, then the languages whose dates are written
/// "5 Ekim 2024" / "5. Oktober 2024" (day, month name, year).
const MONTHS: [[&str; 12]; 5] = [
    ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"],
    ["ocak", "şubat", "mart", "nisan", "mayıs", "haziran", "temmuz", "ağustos", "eylül", "ekim", "kasım", "aralık"],
    ["januar", "februar", "märz", "april", "mai", "juni", "juli", "august", "september", "oktober", "november", "dezember"],
    ["janvier", "février", "mars", "avril", "mai", "juin", "juillet", "août", "septembre", "octobre", "novembre", "décembre"],
    ["gennaio", "febbraio", "marzo", "aprile", "maggio", "giugno", "luglio", "agosto", "settembre", "ottobre", "novembre", "dicembre"],
];

/// Abbreviations that may end in a full stop: English and Turkish ("Oca.", "Şub", "Ağu").
const MONTH_ABBREVIATIONS: [[&str; 12]; 2] = [
    ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"],
    ["oca", "şub", "mar", "nis", "may", "haz", "tem", "ağu", "eyl", "eki", "kas", "ara"],
];

/// One lowercase character for `c`, with Turkish dotted and dotless i the same as i, so
/// "MAYIS", "Mayıs" and "EKİM" match and every character stays one character.
fn fold(c: char) -> char {
    match c {
        'I' | '\u{130}' | '\u{131}' => 'i',
        _ => c.to_lowercase().next().unwrap_or(c),
    }
}

/// Characters `name` covers at `i`, when it stands there as a whole word (any case).
fn word_at(s: &[char], i: usize, name: &str) -> Option<usize> {
    let mut n = 0;
    for c in name.chars() {
        if s.get(i + n).copied().map(fold) != Some(fold(c)) {
            return None;
        }
        n += 1;
    }
    (!s.get(i + n).is_some_and(|c| c.is_alphabetic())).then_some(n)
}

/// A month name or its abbreviation (optionally with a full stop) at `i`.
fn month(s: &[char], i: usize) -> Option<usize> {
    if word(i.checked_sub(1).and_then(|p| s.get(p))) {
        return None;
    }
    if let Some(n) = MONTHS.iter().flatten().filter_map(|m| word_at(s, i, m)).max() {
        return Some(n);
    }
    let n = MONTH_ABBREVIATIONS.iter().flatten().find_map(|m| word_at(s, i, m))?;
    Some(if s.get(i + n) == Some(&'.') { n + 1 } else { n })
}

fn number(s: &[char], i: usize, min: usize, max: usize) -> Option<usize> {
    let n = s[i.min(s.len())..].iter().take(max + 1).take_while(|c| c.is_ascii_digit()).count();
    (n >= min && n <= max).then_some(n)
}

fn date(s: &[char], i: usize) -> Option<usize> {
    if word(i.checked_sub(1).and_then(|p| s.get(p))) {
        return None;
    }
    let spaces = |k: usize| s[k.min(s.len())..].iter().take_while(|c| **c == ' ').count();
    // Numeric: m/d/yy(yy), m-d-yyyy, d.m.yyyy, yyyy-mm-dd.
    if let Some(a) = number(s, i, 1, 4) {
        let sep = s.get(i + a).copied();
        if matches!(sep, Some('/' | '-' | '.'))
            && let Some(b) = number(s, i + a + 1, 1, 2)
            && s.get(i + a + 1 + b).copied() == sep
            && let Some(c) = number(s, i + a + b + 2, if a == 4 { 1 } else { 2 }, if a == 4 { 2 } else { 4 })
            && (a <= 2 || a == 4)
            && !digit(s.get(i + a + b + 2 + c))
        {
            return Some(a + b + c + 2);
        }
        // "5 January 2024", "5 Ekim 2024", "5. Oktober 2024".
        let day = i + a + usize::from(s.get(i + a) == Some(&'.'));
        if a <= 2
            && let k = day + spaces(day)
            && k > day
            && let Some(m) = month(s, k)
        {
            let k2 = k + m + spaces(k + m);
            if let Some(y) = number(s, k2, 4, 4) {
                return Some(k2 + y - i);
            }
        }
        return None;
    }
    // "January 5, 2024" / "Jan. 5 2024".
    let m = month(s, i)?;
    let k = i + m + spaces(i + m);
    let d = number(s, k, 1, 2)?;
    let mut k2 = k + d;
    if s.get(k2) == Some(&',') {
        k2 += 1;
    }
    k2 += spaces(k2);
    let y = number(s, k2, 4, 4)?;
    Some(k2 + y - i)
}

/// Character ranges of `text` matching `pattern`.
pub fn find(pattern: Pattern, text: &[char]) -> Vec<Range<usize>> {
    let f: fn(&[char], usize) -> Option<usize> = match pattern {
        Pattern::Phone => phone,
        Pattern::Email => email,
        Pattern::CreditCard => credit_card,
        Pattern::AustralianAbnAcn => australian_abn_acn,
        Pattern::AustralianTfn => australian_tfn,
        Pattern::Ssn => ssn,
        Pattern::Date => date,
        Pattern::BsbAccount => bsb_account,
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < text.len() {
        match f(text, i) {
            Some(n) if n > 0 => {
                out.push(i..i + n);
                i += n;
            }
            _ => i += 1,
        }
    }
    out
}

/// Character ranges of `text` matching literal `query`.
pub fn find_literal(query: &str, text: &[char], case_sensitive: bool, whole_words: bool) -> Vec<Range<usize>> {
    let needle: Vec<char> = query.chars().collect();
    if needle.is_empty() || needle.len() > text.len() {
        return Vec::new();
    }
    let eq = |a: char, b: char| if case_sensitive { a == b } else { fold(a) == fold(b) };
    let mut out = Vec::new();
    let mut i = 0;
    while i + needle.len() <= text.len() {
        let matched = needle.iter().enumerate().all(|(k, &nc)| eq(text[i + k], nc));
        if matched {
            let boundary_ok = !whole_words || (!word(i.checked_sub(1).and_then(|p| text.get(p))) && !word(text.get(i + needle.len())));
            if boundary_ok {
                out.push(i..i + needle.len());
                i += needle.len();
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Character ranges of `text` matching `target` (preset, literal, or custom regex).
pub fn find_target(target: &RedactionTarget, text: &[char]) -> Result<Vec<Range<usize>>, PatternError> {
    match target {
        RedactionTarget::Preset(p) => Ok(find(*p, text)),
        RedactionTarget::Literal { query, case_sensitive, whole_words } => Ok(find_literal(query, text, *case_sensitive, *whole_words)),
        RedactionTarget::CustomRegex(pattern) => find_regex(pattern, text),
    }
}

// ---------------------------------------------------------------------------
// Bounded linear-time Thompson NFA regex engine (ReDoS-proof, zero dependencies)
// ---------------------------------------------------------------------------

const MAX_REGEX_CHARS: usize = 4096;
const MAX_NFA_STATES: usize = 4096;
const MAX_REPEAT_BOUND: usize = 256;

#[derive(Clone, Debug)]
enum CharPred {
    Literal(char, bool), // (char, case_insensitive)
    Any,
    Digit(bool), // true = \d, false = \D
    Word(bool),  // true = \w, false = \W
    Space(bool), // true = \s, false = \S
    Class { negated: bool, items: Vec<ClassItem>, case_insensitive: bool },
}

#[derive(Clone, Debug)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
}

impl CharPred {
    fn matches(&self, c: char) -> bool {
        match self {
            Self::Literal(target, ci) => {
                if *ci {
                    fold(c) == fold(*target)
                } else {
                    c == *target
                }
            }
            Self::Any => c != '\n',
            Self::Digit(pos) => c.is_ascii_digit() == *pos,
            Self::Word(pos) => (c.is_alphanumeric() || c == '_') == *pos,
            Self::Space(pos) => c.is_whitespace() == *pos,
            Self::Class { negated, items, case_insensitive } => {
                let hit = items.iter().any(|item| match item {
                    ClassItem::Single(t) => {
                        if *case_insensitive {
                            fold(c) == fold(*t)
                        } else {
                            c == *t
                        }
                    }
                    ClassItem::Range(lo, hi) => {
                        if *case_insensitive {
                            let fc = fold(c);
                            fc >= fold(*lo) && fc <= fold(*hi)
                        } else {
                            c >= *lo && c <= *hi
                        }
                    }
                    ClassItem::Digit(p) => c.is_ascii_digit() == *p,
                    ClassItem::Word(p) => (c.is_alphanumeric() || c == '_') == *p,
                    ClassItem::Space(p) => c.is_whitespace() == *p,
                });
                hit != *negated
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Anchor {
    Start,
    End,
    WordBoundary,
    NonWordBoundary,
}

impl Anchor {
    fn matches(self, text: &[char], pos: usize) -> bool {
        let is_w = |idx: Option<usize>| idx.and_then(|i| text.get(i)).is_some_and(|c| c.is_alphanumeric() || *c == '_');
        match self {
            Self::Start => pos == 0 || text.get(pos.wrapping_sub(1)) == Some(&'\n'),
            Self::End => pos == text.len() || text.get(pos) == Some(&'\n'),
            Self::WordBoundary => is_w(pos.checked_sub(1)) != is_w(Some(pos)),
            Self::NonWordBoundary => is_w(pos.checked_sub(1)) == is_w(Some(pos)),
        }
    }
}

#[derive(Clone, Debug)]
enum Expr {
    Empty,
    Char(CharPred),
    Anchor(Anchor),
    Seq(Vec<Expr>),
    Alt(Vec<Expr>),
    Repeat { inner: Box<Expr>, min: usize, max: Option<usize> },
}

struct RegexParser<'a> {
    src: &'a [char],
    pos: usize,
    case_insensitive: bool,
}

impl<'a> RegexParser<'a> {
    fn peek(&self) -> Option<char> {
        self.src.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }

    fn parse_alt(&mut self) -> Result<Expr, PatternError> {
        let mut branches = vec![self.parse_seq()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_seq()?);
        }
        if branches.len() == 1 { Ok(branches.pop().unwrap_or(Expr::Empty)) } else { Ok(Expr::Alt(branches)) }
    }

    fn parse_seq(&mut self) -> Result<Expr, PatternError> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == ')' || c == '|' {
                break;
            }
            if let Some(atom) = self.parse_atom()? {
                let quantified = self.parse_quantifier(atom)?;
                items.push(quantified);
            }
        }
        match items.len() {
            0 => Ok(Expr::Empty),
            1 => Ok(items.pop().unwrap_or(Expr::Empty)),
            _ => Ok(Expr::Seq(items)),
        }
    }

    fn parse_atom(&mut self) -> Result<Option<Expr>, PatternError> {
        let Some(c) = self.next() else { return Ok(None) };
        match c {
            '*' | '+' | '?' => Err(PatternError::InvalidRegex(format!("unexpected quantifier '{c}'"))),
            '.' => Ok(Some(Expr::Char(CharPred::Any))),
            '^' => Ok(Some(Expr::Anchor(Anchor::Start))),
            '$' => Ok(Some(Expr::Anchor(Anchor::End))),
            '\\' => Ok(Some(self.parse_escape()?)),
            '[' => Ok(Some(self.parse_class()?)),
            '(' => {
                let saved_ci = self.case_insensitive;
                if self.peek() == Some('?') {
                    self.pos += 1;
                    match self.peek() {
                        Some(':') => {
                            self.pos += 1;
                        }
                        Some('i') => {
                            self.pos += 1;
                            if self.peek() == Some(')') {
                                self.pos += 1;
                                self.case_insensitive = true;
                                return Ok(None);
                            }
                            if self.peek() == Some(':') {
                                self.pos += 1;
                                self.case_insensitive = true;
                            } else {
                                return Err(PatternError::InvalidRegex("unsupported group flag".into()));
                            }
                        }
                        Some('-') if self.src.get(self.pos + 1) == Some(&'i') => {
                            self.pos += 2;
                            if self.peek() == Some(')') {
                                self.pos += 1;
                                self.case_insensitive = false;
                                return Ok(None);
                            }
                            if self.peek() == Some(':') {
                                self.pos += 1;
                                self.case_insensitive = false;
                            } else {
                                return Err(PatternError::InvalidRegex("unsupported group flag".into()));
                            }
                        }
                        _ => return Err(PatternError::InvalidRegex("unsupported '(?...)' group".into())),
                    }
                }
                let inner = self.parse_alt()?;
                if self.next() != Some(')') {
                    return Err(PatternError::InvalidRegex("unclosed '('".into()));
                }
                self.case_insensitive = saved_ci;
                Ok(Some(inner))
            }
            lit => Ok(Some(Expr::Char(CharPred::Literal(lit, self.case_insensitive)))),
        }
    }

    fn parse_escape(&mut self) -> Result<Expr, PatternError> {
        let Some(c) = self.next() else {
            return Err(PatternError::InvalidRegex("trailing backslash".into()));
        };
        Ok(match c {
            'd' => Expr::Char(CharPred::Digit(true)),
            'D' => Expr::Char(CharPred::Digit(false)),
            'w' => Expr::Char(CharPred::Word(true)),
            'W' => Expr::Char(CharPred::Word(false)),
            's' => Expr::Char(CharPred::Space(true)),
            'S' => Expr::Char(CharPred::Space(false)),
            'b' => Expr::Anchor(Anchor::WordBoundary),
            'B' => Expr::Anchor(Anchor::NonWordBoundary),
            'n' => Expr::Char(CharPred::Literal('\n', false)),
            'r' => Expr::Char(CharPred::Literal('\r', false)),
            't' => Expr::Char(CharPred::Literal('\t', false)),
            other => Expr::Char(CharPred::Literal(other, self.case_insensitive)),
        })
    }

    fn parse_class(&mut self) -> Result<Expr, PatternError> {
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut items = Vec::new();
        let mut first = true;
        while let Some(c) = self.next() {
            if c == ']' && !first {
                return Ok(Expr::Char(CharPred::Class { negated, items, case_insensitive: self.case_insensitive }));
            }
            first = false;
            let item = if c == '\\' {
                let Some(esc) = self.next() else {
                    return Err(PatternError::InvalidRegex("trailing backslash in character class".into()));
                };
                match esc {
                    'd' => ClassItem::Digit(true),
                    'D' => ClassItem::Digit(false),
                    'w' => ClassItem::Word(true),
                    'W' => ClassItem::Word(false),
                    's' => ClassItem::Space(true),
                    'S' => ClassItem::Space(false),
                    'n' => ClassItem::Single('\n'),
                    'r' => ClassItem::Single('\r'),
                    't' => ClassItem::Single('\t'),
                    other => ClassItem::Single(other),
                }
            } else {
                ClassItem::Single(c)
            };
            if let ClassItem::Single(lo) = item
                && self.peek() == Some('-')
                && self.src.get(self.pos + 1).is_some_and(|&hi| hi != ']')
            {
                self.pos += 1; // consume '-'
                let Some(raw_hi) = self.next() else {
                    return Err(PatternError::InvalidRegex("unclosed character class".into()));
                };
                let hi = if raw_hi == '\\' {
                    self.next().ok_or_else(|| PatternError::InvalidRegex("trailing backslash in range".into()))?
                } else {
                    raw_hi
                };
                if lo > hi {
                    return Err(PatternError::InvalidRegex(format!("invalid character range '{lo}-{hi}'")));
                }
                items.push(ClassItem::Range(lo, hi));
            } else {
                items.push(item);
            }
        }
        Err(PatternError::InvalidRegex("unclosed '['".into()))
    }

    fn parse_quantifier(&mut self, atom: Expr) -> Result<Expr, PatternError> {
        let quant = match self.peek() {
            Some('*') => {
                self.pos += 1;
                Some((0, None))
            }
            Some('+') => {
                self.pos += 1;
                Some((1, None))
            }
            Some('?') => {
                self.pos += 1;
                Some((0, Some(1)))
            }
            Some('{') => self.parse_brace_quantifier()?,
            _ => None,
        };
        let Some((min, max)) = quant else { return Ok(atom) };
        // Optional non-greedy `?` modifier accepted without error.
        if self.peek() == Some('?') {
            self.pos += 1;
        }
        if min > MAX_REPEAT_BOUND || max.is_some_and(|m| m > MAX_REPEAT_BOUND || m < min) {
            return Err(PatternError::InvalidRegex("quantifier bounds invalid or too large".into()));
        }
        Ok(Expr::Repeat { inner: Box::new(atom), min, max })
    }

    fn parse_brace_quantifier(&mut self) -> Result<Option<(usize, Option<usize>)>, PatternError> {
        let save = self.pos;
        self.pos += 1; // '{'
        let min_start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == min_start {
            self.pos = save;
            return Ok(None);
        }
        let min_str: String = self.src[min_start..self.pos].iter().collect();
        let Ok(min) = min_str.parse::<usize>() else {
            return Err(PatternError::InvalidRegex("quantifier count overflow".into()));
        };
        let max = match self.peek() {
            Some('}') => {
                self.pos += 1;
                Some(min)
            }
            Some(',') => {
                self.pos += 1;
                if self.peek() == Some('}') {
                    self.pos += 1;
                    None
                } else {
                    let max_start = self.pos;
                    while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                        self.pos += 1;
                    }
                    if self.pos == max_start || self.next() != Some('}') {
                        self.pos = save;
                        return Ok(None);
                    }
                    let max_str: String = self.src[max_start..self.pos - 1].iter().collect();
                    let Ok(m) = max_str.parse::<usize>() else {
                        return Err(PatternError::InvalidRegex("quantifier max overflow".into()));
                    };
                    Some(m)
                }
            }
            _ => {
                self.pos = save;
                return Ok(None);
            }
        };
        Ok(Some((min, max)))
    }
}

enum NfaState {
    Char(CharPred, usize),
    Anchor(Anchor, usize),
    Split(usize, usize),
    Jump(usize),
    Match,
}

struct NfaBuilder {
    states: Vec<NfaState>,
}

impl NfaBuilder {
    fn push(&mut self, state: NfaState) -> Result<usize, PatternError> {
        if self.states.len() >= MAX_NFA_STATES {
            return Err(PatternError::InvalidRegex("regex exceeds maximum NFA state limit".into()));
        }
        let id = self.states.len();
        self.states.push(state);
        Ok(id)
    }

    /// Compile `expr` into an NFA fragment `(entry, exit_jump_placeholder)` where the exit jumps to `next`.
    fn compile(&mut self, expr: &Expr, next: usize) -> Result<usize, PatternError> {
        match expr {
            Expr::Empty => Ok(next),
            Expr::Char(pred) => self.push(NfaState::Char(pred.clone(), next)),
            Expr::Anchor(a) => self.push(NfaState::Anchor(*a, next)),
            Expr::Seq(items) => {
                let mut cur = next;
                for item in items.iter().rev() {
                    cur = self.compile(item, cur)?;
                }
                Ok(cur)
            }
            Expr::Alt(branches) => {
                let mut iter = branches.iter().rev();
                let Some(last) = iter.next() else { return Ok(next) };
                let mut cur = self.compile(last, next)?;
                for branch in iter {
                    let left = self.compile(branch, next)?;
                    cur = self.push(NfaState::Split(left, cur))?;
                }
                Ok(cur)
            }
            Expr::Repeat { inner, min, max } => {
                // Build tail first: either unbounded loop (`*`) or `max - min` optional copies.
                let mut tail = match max {
                    None => {
                        let split_id = self.push(NfaState::Jump(next))?;
                        let body = self.compile(inner, split_id)?;
                        self.states[split_id] = NfaState::Split(body, next);
                        split_id
                    }
                    Some(m) => {
                        let mut cur = next;
                        for _ in 0..m.saturating_sub(*min) {
                            let body = self.compile(inner, cur)?;
                            cur = self.push(NfaState::Split(body, cur))?;
                        }
                        cur
                    }
                };
                for _ in 0..*min {
                    tail = self.compile(inner, tail)?;
                }
                Ok(tail)
            }
        }
    }
}

struct CompiledRegex {
    states: Vec<NfaState>,
    start: usize,
}

impl CompiledRegex {
    fn compile(pattern: &str) -> Result<Self, PatternError> {
        let chars: Vec<char> = pattern.chars().collect();
        if chars.is_empty() {
            return Err(PatternError::InvalidRegex("pattern must not be empty".into()));
        }
        if chars.len() > MAX_REGEX_CHARS {
            return Err(PatternError::InvalidRegex(format!("pattern exceeds {MAX_REGEX_CHARS} characters")));
        }
        let mut parser = RegexParser { src: &chars, pos: 0, case_insensitive: false };
        let expr = parser.parse_alt()?;
        if parser.pos != chars.len() {
            return Err(PatternError::InvalidRegex(format!("unexpected '{}' at position {}", chars[parser.pos], parser.pos)));
        }
        let mut builder = NfaBuilder { states: Vec::new() };
        let accept = builder.push(NfaState::Match)?;
        let start = builder.compile(&expr, accept)?;
        Ok(Self { states: builder.states, start })
    }

    /// Run Thompson NFA simulation starting at `start_pos`, returning the longest match end index.
    fn longest_match_at(&self, text: &[char], start_pos: usize) -> Option<usize> {
        let n = self.states.len();
        let mut gen_mark = vec![0_u32; n];
        let mut gen_id = 1_u32;
        let mut current: Vec<usize> = Vec::new();
        let mut next: Vec<usize> = Vec::new();

        let add_closure = |seed: usize, pos: usize, gen_id: u32, gen_mark: &mut [u32], out: &mut Vec<usize>| {
            let mut stack = vec![seed];
            while let Some(s) = stack.pop() {
                if gen_mark[s] == gen_id {
                    continue;
                }
                gen_mark[s] = gen_id;
                match &self.states[s] {
                    NfaState::Split(a, b) => {
                        stack.push(*b);
                        stack.push(*a);
                    }
                    NfaState::Jump(target) => stack.push(*target),
                    NfaState::Anchor(anchor, target) => {
                        if anchor.matches(text, pos) {
                            stack.push(*target);
                        }
                    }
                    NfaState::Char(_, _) | NfaState::Match => out.push(s),
                }
            }
        };

        add_closure(self.start, start_pos, gen_id, &mut gen_mark, &mut current);
        let mut best_end: Option<usize> = if current.iter().any(|&s| matches!(self.states[s], NfaState::Match)) { Some(start_pos) } else { None };

        for pos in start_pos..text.len() {
            if current.is_empty() {
                break;
            }
            let ch = text[pos];
            gen_id = gen_id.wrapping_add(1);
            if gen_id == 0 {
                gen_mark.fill(0);
                gen_id = 1;
            }
            next.clear();
            for &s in &current {
                if let NfaState::Char(pred, target) = &self.states[s]
                    && pred.matches(ch)
                {
                    add_closure(*target, pos + 1, gen_id, &mut gen_mark, &mut next);
                }
            }
            if next.iter().any(|&s| matches!(self.states[s], NfaState::Match)) {
                best_end = Some(pos + 1);
            }
            std::mem::swap(&mut current, &mut next);
        }
        best_end
    }

    fn find_all(&self, text: &[char]) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < text.len() {
            match self.longest_match_at(text, i) {
                Some(end) if end > i => {
                    out.push(i..end);
                    i = end;
                }
                _ => i += 1,
            }
        }
        out
    }
}

/// Find non-overlapping character ranges in `text` matching a custom regular expression.
///
/// Uses a bounded linear-time Thompson NFA engine (guaranteed free of catastrophic backtracking).
pub fn find_regex(regex: &str, text: &[char]) -> Result<Vec<Range<usize>>, PatternError> {
    let compiled = CompiledRegex::compile(regex)?;
    Ok(compiled.find_all(text))
}

/// The most entries a word list keeps (Find Text ▸ Multiple words or phrases).
pub const MAX_WORDS: usize = 1000;
/// The most characters an entry keeps.
pub const MAX_WORD_CHARS: usize = 256;

/// A word list from text with one word or phrase per line: trimmed, without empty lines or
/// repeats, in order, at most [`MAX_WORDS`] entries of at most [`MAX_WORD_CHARS`] characters.
pub fn word_list(text: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    text.lines()
        .map(|l| l.trim().chars().take(MAX_WORD_CHARS).collect::<String>())
        .filter(|w| !w.is_empty() && seen.insert(w.clone()))
        .take(MAX_WORDS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_lists_are_trimmed_unique_and_bounded() {
        assert_eq!(word_list("  John Smith \n\n\tACME\r\nJohn Smith\n  \nő ű"), ["John Smith", "ACME", "ő ű"]);
        let long = "é".repeat(MAX_WORD_CHARS + 10);
        assert_eq!(word_list(&long)[0].chars().count(), MAX_WORD_CHARS);
        let many: String = (0..MAX_WORDS + 50).map(|i| format!("w{i}\n")).collect();
        let list = word_list(&many);
        assert_eq!((list.len(), list.last().map(String::as_str)), (MAX_WORDS, Some("w999")));
        assert!(word_list("").is_empty());
    }

    fn found(p: Pattern, s: &str) -> Vec<String> {
        let c: Vec<char> = s.chars().collect();
        find(p, &c).into_iter().map(|r| c[r].iter().collect()).collect()
    }

    #[test]
    fn phone_numbers() {
        assert_eq!(
            found(Pattern::Phone, "Call (555) 123-4567 or 555.987.6543, +1 555 222 3333; not 12345 or 5551234567890"),
            ["(555) 123-4567", "555.987.6543", "+1 555 222 3333"]
        );
        // #525: international numbers match whole; "+49" used to stay visible.
        assert_eq!(found(Pattern::Phone, "Tel. +49 2151 123456."), ["+49 2151 123456"]);
        assert_eq!(
            found(Pattern::Phone, "+44 20 7946 0018, +33 1 23 45 67 89, +49 (0) 2151 123456, (0211) 123456, 030 12345678, 01 23 45 67 89"),
            ["+44 20 7946 0018", "+33 1 23 45 67 89", "+49 (0) 2151 123456", "(0211) 123456", "030 12345678", "01 23 45 67 89"]
        );
        // Australian mobile (`04xx xxx xxx`, `+61 4xx xxx xxx`), landlines (`(02) xxxx xxxx`, `03 xxxx xxxx`), and 1300/1800.
        assert_eq!(
            found(
                Pattern::Phone,
                "Mob 0412 345 678, alt 0499-888-777, intl +61 412 345 678, Syd (02) 9876 5432, Melb (03) 9012-3456, Bris 07 3123 4567, support 1300 650 123"
            ),
            ["0412 345 678", "0499-888-777", "+61 412 345 678", "(02) 9876 5432", "(03) 9012-3456", "07 3123 4567", "1300 650 123"]
        );
        // Not phone numbers: day-first dates, decimals, unseparated, too short or too long.
        assert_eq!(
            found(
                Pattern::Phone,
                "on 01.10.2026 or 09-10-2026, ratio 0.1234567, id 0211123456, +4921511234567, +1 234 567, 0211 12, +49 1234 5678 9012 3456"
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn emails() {
        assert_eq!(
            found(Pattern::Email, "Write to ada.lovelace+pdf@example.co.uk, or bob@host (no TLD) or x@y.z."),
            ["ada.lovelace+pdf@example.co.uk"]
        );
    }

    #[test]
    fn internationalized_emails() {
        assert_eq!(
            found(Pattern::Email, "Yazın: ayşe.yılmaz@örnek.com.tr, ÇAĞLAR@ŞİRKET.COM.TR; müller@bücher.de, иван@пример.рф, josé@correo.es."),
            ["ayşe.yılmaz@örnek.com.tr", "ÇAĞLAR@ŞİRKET.COM.TR", "müller@bücher.de", "иван@пример.рф", "josé@correo.es"]
        );
        // Text in scripts without spaces stays out of the address around it.
        assert_eq!(found(Pattern::Email, "メールはtaro@example.jpまで、联系support@example.cn谢谢"), ["taro@example.jp", "support@example.cn"]);
        // Still no address without a dot in the domain or with a one-letter or numeric TLD.
        assert_eq!(found(Pattern::Email, "ayşe@örnek, ş@ğ.ü, kişi@alan.123, a@b.c"), Vec::<String>::new());
    }

    #[test]
    fn credit_cards_need_a_valid_checksum() {
        assert_eq!(
            found(
                Pattern::CreditCard,
                "Visa 4111 1111 1111 1111, bad 4111 1111 1111 1112, amex 3782-822463-10005, zeroes 0000 0000 0000 0000, invoice 9876 5432 1098 7654"
            ),
            ["4111 1111 1111 1111", "3782-822463-10005"]
        );
        assert!(is_valid_luhn(&[4, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]));
        assert!(!is_valid_luhn(&[4, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2]));
        assert!(!is_valid_luhn(&[0; 16]));
    }

    #[test]
    fn australian_abn_and_acn_use_real_checksums() {
        // Official ATO example ABNs: 51 824 753 556 and 53 004 085 616.
        // Official ASIC example ACNs: 004 085 616 and 005 749 986.
        // Invalid ABNs/ACNs differ by 1 in the check digit and must be rejected.
        assert_eq!(
            found(
                Pattern::AustralianAbnAcn,
                "ABN 51 824 753 556, invalid ABN 51 824 753 557, compact 53004085616, ACN 004 085 616, bad ACN 004 085 615, dashed 005-749-986, zeros 000 000 000"
            ),
            ["51 824 753 556", "53004085616", "004 085 616", "005-749-986"]
        );
        assert!(is_valid_abn(&[5, 1, 8, 2, 4, 7, 5, 3, 5, 5, 6]));
        assert!(!is_valid_abn(&[5, 1, 8, 2, 4, 7, 5, 3, 5, 5, 5]));
        assert!(!is_valid_abn(&[0, 1, 8, 2, 4, 7, 5, 3, 5, 5, 6]));
        assert!(is_valid_acn(&[0, 0, 4, 0, 8, 5, 6, 1, 6]));
        assert!(!is_valid_acn(&[0, 0, 4, 0, 8, 5, 6, 1, 7]));
        assert!(!is_valid_acn(&[0; 9]));
    }

    #[test]
    fn australian_tfn_uses_ato_mod11_checksum() {
        // Valid 9-digit TFN: 865 414 088 (sum = 264 = 11 * 24).
        // Valid 8-digit legacy TFN: 371 186 29 (sum = 176 = 11 * 16).
        assert_eq!(
            found(Pattern::AustralianTfn, "TFN 865 414 088, invalid 865 414 089, legacy 371 186 29, plain8 37118629, compact 865414088"),
            ["865 414 088", "371 186 29", "865414088"]
        );
        assert!(is_valid_tfn(&[8, 6, 5, 4, 1, 4, 0, 8, 8]));
        assert!(!is_valid_tfn(&[8, 6, 5, 4, 1, 4, 0, 8, 7]));
        assert!(is_valid_tfn(&[3, 7, 1, 1, 8, 6, 2, 9]));
    }

    #[test]
    fn australian_bsb_and_account_numbers() {
        assert_eq!(
            found(
                Pattern::BsbAccount,
                "Pay to BSB: 062-000 Acc: 1234 5678 or standalone 082-057 98765432, branch 012-345; not SSN 123-45-6789 or 001-234 or 555-123-4567"
            ),
            ["BSB: 062-000 Acc: 1234 5678", "082-057 98765432", "012-345"]
        );
    }

    #[test]
    fn social_security_numbers() {
        assert_eq!(
            found(Pattern::Ssn, "SSN 123-45-6789 and 123 45 6789; invalid 000-12-3456, 666-12-3456, 912-12-3456, 1234-56-7890"),
            ["123-45-6789", "123 45 6789"]
        );
        assert_eq!(Pattern::from_id("us-ssn"), Some(Pattern::US_SSN));
        assert_eq!(Pattern::from_id("abn"), Some(Pattern::AustralianAbnAcn));
        assert_eq!(Pattern::from_id("tfn"), Some(Pattern::AustralianTfn));
        assert_eq!(Pattern::from_id("bsb"), Some(Pattern::BsbAccount));
    }

    #[test]
    fn dates() {
        assert_eq!(
            found(Pattern::Date, "Due 10/01/2026, 2026-10-01, 1.10.26, March 5, 2024, Jan. 7 2025 and 5 June 2023; not 10/2026 or Mayday 12"),
            ["10/01/2026", "2026-10-01", "1.10.26", "March 5, 2024", "Jan. 7 2025", "5 June 2023"]
        );
    }

    #[test]
    fn dates_with_turkish_month_names_in_any_case() {
        assert_eq!(
            found(Pattern::Date, "Tarih: 10 Ekim 2026, 3 Mayıs 2025, 5 Şubat 2024, 5 ŞUBAT 2024, 3 MAYIS 2025, 1 EKİM 2026 ve 9 kasım 2023."),
            ["10 Ekim 2026", "3 Mayıs 2025", "5 Şubat 2024", "5 ŞUBAT 2024", "3 MAYIS 2025", "1 EKİM 2026", "9 kasım 2023"]
        );
        assert_eq!(
            found(Pattern::Date, "12 Oca 2024, 7 Şub. 2025, 30 Ağu 2023, 1 ARA. 2022, 2 Haz 2021"),
            ["12 Oca 2024", "7 Şub. 2025", "30 Ağu 2023", "1 ARA. 2022", "2 Haz 2021"]
        );
        // Words that only start like a month, or a month without a day and year, stay.
        assert_eq!(
            found(Pattern::Date, "5 Martı 2024, Ekimde 2026, 3 Mayısta 2025, ara 2024, Kasım ayında, 12 Aralık, Aralık 2024"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn dates_with_german_french_and_italian_month_names() {
        assert_eq!(
            found(Pattern::Date, "am 10. Oktober 2026, 3 März 2025, le 14 juillet 2024, 1 août 2023, il 25 dicembre 2022"),
            ["10. Oktober 2026", "3 März 2025", "14 juillet 2024", "1 août 2023", "25 dicembre 2022"]
        );
        // "Mai" alone, a dotted day without a month and an unknown word are not dates.
        assert_eq!(found(Pattern::Date, "Mai 2024, Kapitel 5. Absatz 2024, 5 Oktoberfest 2024"), Vec::<String>::new());
    }

    #[test]
    fn custom_regex_and_literal_search_work_and_resist_redos() {
        let chars: Vec<char> = "Invoice INV-2026-0042 and inv-2026-9999; ClientID: ABC_123".chars().collect();
        let rx_hits: Vec<String> = find_regex(r"(?i)\bINV-\d{4}-\d{4}\b", &chars).unwrap().into_iter().map(|r| chars[r].iter().collect()).collect();
        assert_eq!(rx_hits, ["INV-2026-0042", "inv-2026-9999"]);

        let lit_hits: Vec<String> = find_literal("inv-2026", &chars, false, false).into_iter().map(|r| chars[r].iter().collect()).collect();
        assert_eq!(lit_hits, ["INV-2026", "inv-2026"]);

        let whole_hits: Vec<String> = find_literal("INV", &chars, true, true).into_iter().map(|r| chars[r].iter().collect()).collect();
        assert_eq!(whole_hits, ["INV"]);

        // Classic ReDoS pattern runs in linear time without stalling.
        let evil: Vec<char> = format!("{}!", "a".repeat(60)).chars().collect();
        assert!(find_regex("(a+)+b", &evil).unwrap().is_empty());

        // Malformed regexes return clean errors instead of panicking.
        assert!(find_regex("", &chars).is_err());
        assert!(find_regex("[unclosed", &chars).is_err());
        assert!(find_regex("(unclosed", &chars).is_err());
        assert!(find_regex("a{9999}", &chars).is_err());
    }

    #[test]
    fn case_folding_keeps_one_character_per_character() {
        let s: Vec<char> = "\u{130}\u{131}I\u{15E}".chars().collect();
        assert_eq!(s.iter().copied().map(fold).collect::<String>(), "iii\u{15F}");
    }
}
