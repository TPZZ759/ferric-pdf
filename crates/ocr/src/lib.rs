//! pdfcraft-ocr — Scan & OCR ▸ Recognize text (L4).
//!
//! Recognition runs PaddleOCR's PP-OCR models (Apache-2.0, fetched by `cargo xtask models`; see
//! ATTRIBUTION.toml) on the pure-Rust rten engine, which reads their ONNX files directly. The
//! caller renders a page to pixels; [`Ocr::recognize_language`] finds the lines of text in them
//! (the detection model), reads each line (the recognition model for the document's language)
//! and places every word. [`text_layer`] turns words placed in user space into page content:
//! invisible text (rendering mode 3) over each word, so the page becomes a searchable image
//! (Acrobat's "Searchable Image (Exact)": the image is left untouched).
//!
//! One recognition model reads Chinese, Japanese and the Latin alphabet with its accents (French,
//! German, Polish, Czech, Turkish, …); optional script packs read Korean, Cyrillic, Arabic,
//! Devanagari, Thai, Tamil, Telugu, Greek and Hebrew ([`Script`]).

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod det;
mod fill;
pub mod handwriting;
mod image;
mod lists;
mod mixed;
mod order;
mod prep;
mod rec;
mod trocr;

pub use handwriting::{
    CubicSegment, HandwritingLine, HandwritingOptions, HandwritingPage, InkLayer, LineStyleMetrics, ScriptKind, VectorInkContour, extract_ink_layer,
    vectorize_ink_paths,
};
pub use trocr::{TROCR_DECODER_MODEL, TROCR_ENCODER_MODEL, TROCR_TOKENIZER};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub use pdfcraft_fonts::helvetica_width;

/// The model files, as named in ATTRIBUTION.toml: text detection, and the recognition model
/// (with its character list) for Chinese, Japanese and Latin-alphabet languages.
pub const DETECTION_MODEL: &str = "ppocr-det.onnx";
pub const RECOGNITION_MODEL: &str = "ppocr-rec.onnx";
pub const RECOGNITION_DICT: &str = "ppocr-rec.yml";
/// The larger models of the accurate setting ([`Options::accurate`]), either or both installed.
pub const ACCURATE_DETECTION_MODEL: &str = "ppocr-det-medium.onnx";
pub const ACCURATE_RECOGNITION_MODEL: &str = "ppocr-rec-medium.onnx";
pub const ACCURATE_RECOGNITION_DICT: &str = "ppocr-rec-medium.yml";

/// The language code that has recognition tell the script from the page itself.
pub const AUTO: &str = "auto";

/// The writing systems the recognition models read, one model each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Script {
    /// Chinese, Japanese and the Latin alphabet (with accents), plus Greek letters in Latin text.
    Main,
    Korean,
    /// Bulgarian, Serbian, Macedonian, Kazakh, Kyrgyz, Mongolian, Tajik and other Cyrillic
    /// alphabets.
    Cyrillic,
    /// Russian, Ukrainian and Belarusian.
    EastSlavic,
    /// Arabic, Persian, Urdu, Pashto, Uyghur (read right to left).
    Arabic,
    Devanagari,
    Thai,
    Tamil,
    Telugu,
    Greek,
    /// Hebrew (and Latin words in Hebrew text); read word by word.
    Hebrew,
}

impl Script {
    pub const ALL: [Script; 11] = [
        Script::Main,
        Script::Korean,
        Script::Cyrillic,
        Script::EastSlavic,
        Script::Arabic,
        Script::Devanagari,
        Script::Thai,
        Script::Tamil,
        Script::Telugu,
        Script::Greek,
        Script::Hebrew,
    ];

    /// The model's file name without extension: `<stem>.onnx` and its character list,
    /// `<stem>.yml` (PaddleOCR's `inference.yml`) or `<stem>.txt` (one character a line).
    pub fn stem(self) -> &'static str {
        match self {
            Script::Main => "ppocr-rec",
            Script::Korean => "ppocr-rec-korean",
            Script::Cyrillic => "ppocr-rec-cyrillic",
            Script::EastSlavic => "ppocr-rec-eslav",
            Script::Arabic => "ppocr-rec-arabic",
            Script::Devanagari => "ppocr-rec-devanagari",
            Script::Thai => "ppocr-rec-thai",
            Script::Tamil => "ppocr-rec-tamil",
            Script::Telugu => "ppocr-rec-telugu",
            Script::Greek => "ppocr-rec-greek",
            Script::Hebrew => "ppocr-rec-hebrew",
        }
    }

    /// Whether lines are read right to left.
    pub fn rtl(self) -> bool {
        matches!(self, Script::Arabic | Script::Hebrew)
    }

    /// Whether the model reads single words (cut out of a line at the gaps between them) rather
    /// than whole lines, and gives each in logical order.
    fn word_by_word(self) -> bool {
        self == Script::Hebrew
    }
}

/// The document languages recognition reads (ISO 639-1, or BCP 47 where a script or region
/// matters), with their English names: English (the default) first, then [`AUTO`], then
/// alphabetically.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    (AUTO, "Detect automatically"),
    ("af", "Afrikaans"),
    ("sq", "Albanian"),
    ("ar", "Arabic"),
    ("eu", "Basque"),
    ("be", "Belarusian"),
    ("bs", "Bosnian"),
    ("bg", "Bulgarian"),
    ("ca", "Catalan"),
    ("zh-Hans", "Chinese (Simplified)"),
    ("zh-Hant", "Chinese (Traditional)"),
    ("hr", "Croatian"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("nl", "Dutch"),
    ("eo", "Esperanto"),
    ("et", "Estonian"),
    ("fil", "Filipino"),
    ("fi", "Finnish"),
    ("fr", "French"),
    ("gl", "Galician"),
    ("de", "German"),
    ("el", "Greek"),
    ("he", "Hebrew"),
    ("hi", "Hindi"),
    ("hu", "Hungarian"),
    ("is", "Icelandic"),
    ("id", "Indonesian"),
    ("ga", "Irish"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("kk", "Kazakh"),
    ("ko", "Korean"),
    ("ky", "Kyrgyz"),
    ("la", "Latin"),
    ("lv", "Latvian"),
    ("lt", "Lithuanian"),
    ("mk", "Macedonian"),
    ("ms", "Malay"),
    ("mt", "Maltese"),
    ("mr", "Marathi"),
    ("mn", "Mongolian"),
    ("ne", "Nepali"),
    ("nb", "Norwegian"),
    ("ps", "Pashto"),
    ("fa", "Persian"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("sa", "Sanskrit"),
    ("sr", "Serbian (Cyrillic)"),
    ("sr-Latn", "Serbian (Latin)"),
    ("sk", "Slovak"),
    ("sl", "Slovenian"),
    ("es", "Spanish"),
    ("sw", "Swahili"),
    ("sv", "Swedish"),
    ("tg", "Tajik"),
    ("ta", "Tamil"),
    ("te", "Telugu"),
    ("th", "Thai"),
    ("tr", "Turkish"),
    ("uk", "Ukrainian"),
    ("ur", "Urdu"),
    ("ug", "Uyghur"),
    ("cy", "Welsh"),
];

/// Other spellings people write for a code in [`LANGUAGES`] (lower case): old ISO 639 codes and
/// the Chinese region tags. [`language_code`] reads them.
pub const LANGUAGE_ALIASES: &[(&str, &str)] = &[
    ("zh", "zh-Hans"),
    ("zh-cn", "zh-Hans"),
    ("zh-sg", "zh-Hans"),
    ("zh-tw", "zh-Hant"),
    ("zh-hk", "zh-Hant"),
    ("zh-mo", "zh-Hant"),
    ("iw", "he"),
    ("in", "id"),
    ("tl", "fil"),
    ("no", "nb"),
];

/// The code in [`LANGUAGES`] that `code` means, or `None` when it means no language there. Case
/// doesn't matter, nor does `_` for `-`; an alias in [`LANGUAGE_ALIASES`] counts; and a region or
/// script tag that isn't listed falls back to the code before it (`en-GB` is `en`, `zh-Hant-HK` is
/// `zh-Hant`).
pub fn language_code(code: &str) -> Option<&'static str> {
    let mut key = code.trim().replace('_', "-").to_ascii_lowercase();
    loop {
        if let Some(l) = LANGUAGES.iter().find(|(c, _)| c.to_ascii_lowercase() == key) {
            return Some(l.0);
        }
        if let Some((_, to)) = LANGUAGE_ALIASES.iter().find(|(from, _)| *from == key) {
            return Some(*to);
        }
        key = key.rsplit_once('-')?.0.to_owned();
    }
}

/// The model that reads `language` (a code from [`LANGUAGES`]). [`AUTO`] needs only the main model
/// installed (it tries the packs that are), so it maps to [`Script::Main`] here; recognition
/// picks the script from the page.
pub fn script(language: &str) -> Option<Script> {
    Some(match language {
        AUTO => Script::Main,
        "ko" => Script::Korean,
        "ru" | "uk" | "be" => Script::EastSlavic,
        "bg" | "sr" | "mk" | "kk" | "ky" | "mn" | "tg" => Script::Cyrillic,
        "ar" | "fa" | "ur" | "ps" | "ug" => Script::Arabic,
        "hi" | "mr" | "ne" | "sa" => Script::Devanagari,
        "th" => Script::Thai,
        "ta" => Script::Tamil,
        "te" => Script::Telugu,
        "el" => Script::Greek,
        "he" => Script::Hebrew,
        l if LANGUAGES.iter().any(|x| x.0 == l) => Script::Main,
        _ => return None,
    })
}

/// The language code that stands for `script`'s model: the first language it reads (English for
/// the main model).
pub fn language_for(script: Script) -> &'static str {
    LANGUAGES.iter().find(|(c, _)| *c != AUTO && self::script(c) == Some(script)).map_or("en", |l| l.0)
}

/// The English name of `language`.
pub fn language_name(language: &str) -> &str {
    LANGUAGES.iter().find(|l| l.0 == language).map_or(language, |l| l.1)
}

#[derive(Debug, thiserror::Error)]
pub enum OcrError {
    /// Shown to end users (release packages ship the models; a source build fetches them with
    /// `cargo xtask models`). The UI catalogs key this exact text.
    #[error("the text recognition models are not installed (reinstall PdfCraft, or set PDFCRAFT_MODELS to the folder that holds them)")]
    NoModels,
    /// A script pack that isn't installed.
    #[error("the text recognition model for {0} is not installed (reinstall PdfCraft, or set PDFCRAFT_MODELS to the folder that holds it)")]
    NoLanguageModel(String),
    /// The accurate setting without its models.
    #[error("the accurate text recognition models are not installed (reinstall PdfCraft, or set PDFCRAFT_MODELS to the folder that holds them)")]
    NoAccurateModels,
    #[error("text recognition doesn't read {0:?}")]
    UnknownLanguage(String),
    #[error("loading {0}: {1}")]
    Load(String, String),
    #[error("text recognition failed: {0}")]
    Recognize(String),
    #[error("the image is empty")]
    EmptyImage,
}

/// Where the model files are.
#[derive(Clone, Debug, PartialEq)]
pub struct Models {
    pub dir: PathBuf,
    pub detection: PathBuf,
    pub recognition: PathBuf,
}

impl Models {
    /// The models in `dir`, if detection and the main recognition model (with its character
    /// list) are there. Script packs are optional.
    pub fn in_dir(dir: &Path) -> Option<Models> {
        let m = Models { dir: dir.to_path_buf(), detection: dir.join(DETECTION_MODEL), recognition: dir.join(RECOGNITION_MODEL) };
        (m.detection.is_file() && m.recognition.is_file() && dir.join(RECOGNITION_DICT).is_file()).then_some(m)
    }

    /// The recognition model and character list for `script`, if installed.
    pub fn recognizer(&self, script: Script) -> Option<(PathBuf, PathBuf)> {
        let onnx = self.dir.join(format!("{}.onnx", script.stem()));
        let list = ["yml", "txt"].iter().map(|e| self.dir.join(format!("{}.{e}", script.stem()))).find(|p| p.is_file())?;
        onnx.is_file().then_some((onnx, list))
    }

    /// The accurate setting's models that are installed: detection, and recognition with its
    /// character list.
    pub fn accurate(&self) -> (Option<PathBuf>, Option<(PathBuf, PathBuf)>) {
        let det = self.dir.join(ACCURATE_DETECTION_MODEL);
        let (onnx, yml) = (self.dir.join(ACCURATE_RECOGNITION_MODEL), self.dir.join(ACCURATE_RECOGNITION_DICT));
        (det.is_file().then_some(det), (onnx.is_file() && yml.is_file()).then_some((onnx, yml)))
    }

    /// Whether the offline TrOCR Transformer handwriting models are installed beside the OCR models.
    pub fn has_handwriting(&self) -> bool {
        self.dir.join(TROCR_ENCODER_MODEL).is_file() && self.dir.join(TROCR_DECODER_MODEL).is_file() && self.dir.join(TROCR_TOKENIZER).is_file()
    }

    /// The languages whose recognition model is installed.
    pub fn languages(&self) -> Vec<&'static str> {
        LANGUAGES.iter().filter(|(code, _)| script(code).is_some_and(|s| self.recognizer(s).is_some())).map(|l| l.0).collect()
    }

    /// Look for the models: `$PDFCRAFT_MODELS`, then where the release packages install them
    /// beside the executable ([`Models::dirs_beside_exe`]), then the source tree's `assets/models/`.
    pub fn find() -> Option<Models> {
        Self::search_dirs().iter().find_map(|d| Self::in_dir(d))
    }

    /// The directories [`Models::find`] looks in, in order.
    pub fn search_dirs() -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(d) = std::env::var_os("PDFCRAFT_MODELS") {
            dirs.push(PathBuf::from(d));
        }
        if let Some(exe) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
            dirs.extend(Self::dirs_beside_exe(&exe));
        }
        dirs.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/models"));
        dirs
    }

    /// Where the release packages put the models, relative to the directory holding the
    /// executable (packaging/*):
    /// - `models/` beside it: the Windows MSI and portable zip;
    /// - `../Resources/models`: the macOS app bundle (`Contents/MacOS` → `Contents/Resources`);
    /// - `../share/pdfcraft/models`: the FHS-style trees (`bin/` → `share/`) of the Linux
    ///   deb/rpm/tar.gz/AppImage/Flatpak and the FreeBSD tarball, wherever they are installed.
    pub fn dirs_beside_exe(exe_dir: &Path) -> Vec<PathBuf> {
        vec![exe_dir.join("models"), exe_dir.join("../Resources/models"), exe_dir.join("../share/pdfcraft/models")]
    }
}

/// A recognised word: its text, its box in image pixels `[left, top, right, bottom]`, and how sure
/// the model was of it (the mean probability of its characters, 0 to 1).
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub rect: [f32; 4],
    pub confidence: f32,
}

/// Words read with less confidence than this are worth a second look (Acrobat's "suspects").
pub const LOW_CONFIDENCE: f32 = 0.8;

/// A recognised line of words, in reading order.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Line {
    pub words: Vec<Word>,
}

impl Line {
    pub fn text(&self) -> String {
        self.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
    }

    /// The box around all the words.
    fn bounds(&self) -> [f32; 4] {
        self.words.iter().fold([f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY], |a, w| {
            [a[0].min(w.rect[0]), a[1].min(w.rect[1]), a[2].max(w.rect[2]), a[3].max(w.rect[3])]
        })
    }
}

/// The page's skew, as the slope of its text lines (median over lines of several words, within
/// ±0.2: about 11°). A scan fed in a little crooked has every line sloping the same way.
fn skew(lines: &[Line]) -> f32 {
    let centre = |w: &Word| ((w.rect[0] + w.rect[2]) / 2.0, (w.rect[1] + w.rect[3]) / 2.0);
    let mut slopes: Vec<f32> = lines
        .iter()
        .filter_map(|l| {
            let first = l.words.iter().min_by(|a, b| a.rect[0].total_cmp(&b.rect[0]))?;
            let last = l.words.iter().max_by(|a, b| a.rect[2].total_cmp(&b.rect[2]))?;
            let ((x0, y0), (x1, y1)) = (centre(first), centre(last));
            let h = l.bounds()[3] - l.bounds()[1];
            (x1 - x0 > 4.0 * h.max(1.0)).then(|| (y1 - y0) / (x1 - x0))
        })
        .filter(|s| s.is_finite())
        .collect();
    slopes.sort_by(f32::total_cmp);
    slopes.get(slopes.len() / 2).copied().unwrap_or(0.0).clamp(-0.2, 0.2)
}

/// Put lines in reading order ([`order`]), measured along and across the page's text direction
/// ([`skew`]), so a crooked scan reads in the same order.
fn reading_order(mut lines: Vec<Line>, rtl: bool) -> Vec<Line> {
    lines.retain(|l| !l.words.is_empty());
    let slope = skew(&lines);
    order::reading_order(lines, slope, rtl)
}

/// How a scan is cleaned up before it is read. Each step looks at the page first and leaves it
/// alone when it isn't needed, so a clean page reads the same with or without them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preprocess {
    /// Even out uneven lighting, shadows, yellowed or tinted paper.
    pub flatten: bool,
    /// Remove what shows through from the back of the sheet.
    pub remove_bleed: bool,
    /// Remove salt-and-pepper speckles, when the page is speckled.
    pub despeckle: bool,
    /// Straighten a crooked page before reading it.
    pub deskew: bool,
    /// Look for lines in small print at twice the size.
    pub upscale: bool,
    /// Tell a page turned a quarter turn, a half turn or three quarters from its lines, and read
    /// it the right way up.
    pub orient: bool,
}

impl Default for Preprocess {
    fn default() -> Self {
        Preprocess { flatten: true, remove_bleed: true, despeckle: true, deskew: true, upscale: true, orient: true }
    }
}

impl Preprocess {
    /// Every step off: the page is read exactly as given.
    pub const NONE: Preprocess = Preprocess { flatten: false, remove_bleed: false, despeckle: false, deskew: false, upscale: false, orient: false };
}

/// How recognition reads a page.
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    /// A code from [`LANGUAGES`], or [`AUTO`].
    pub language: String,
    pub preprocess: Preprocess,
    /// For languages read by a script pack: let the main model re-read the lines with digits or
    /// Latin words in them (and lines the pack is unsure of), and keep the better reading.
    pub second_opinion: bool,
    /// Read with the larger, slower models ([`Models::accurate`]); an error when they aren't
    /// installed.
    pub accurate: bool,
    /// Let the other installed models re-read the parts of lines the page's model is unsure of or
    /// reads in a script it doesn't own (a Korean or Arabic word in an English line, a Polish line
    /// on a Greek page), and keep the reading by the model that owns the script.
    pub mixed_scripts: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { language: "en".into(), preprocess: Preprocess::default(), second_opinion: true, accurate: false, mixed_scripts: true }
    }
}

impl Options {
    pub fn language(language: &str) -> Options {
        Options { language: language.into(), ..Default::default() }
    }
}

/// What recognition found on a page.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Page {
    /// In reading order.
    pub lines: Vec<Line>,
    /// The model that read it (for [`AUTO`], the one detected).
    pub script: Option<Script>,
    /// How crooked the page was, in degrees (lines running down to the right are positive).
    pub skew: f32,
    /// How many quarter turns clockwise the image had to be turned to read it upright (0 to 3).
    /// Word boxes are in the image as given; [`PlacedWord::place_turned`] places them.
    pub orientation: u8,
}

impl Page {
    pub fn words(&self) -> impl Iterator<Item = &Word> {
        self.lines.iter().flat_map(|l| &l.words)
    }

    /// The mean confidence of its words (0 when there are none).
    pub fn confidence(&self) -> f32 {
        let (n, sum) = self.words().fold((0usize, 0f32), |(n, s), w| (n + 1, s + w.confidence));
        if n == 0 { 0.0 } else { sum / n as f32 }
    }

    /// How many words were read with less than [`LOW_CONFIDENCE`].
    pub fn low_confidence_words(&self) -> usize {
        self.words().filter(|w| w.confidence < LOW_CONFIDENCE).count()
    }
}

/// A loaded recogniser. Loading takes a moment; keep one and reuse it. Script packs and the
/// accurate models load the first time they are needed.
pub struct Ocr {
    models: Models,
    detector: det::Detector,
    main: Arc<rec::Recognizer>,
    packs: Mutex<HashMap<Script, Arc<rec::Recognizer>>>,
    accurate: Mutex<Option<Arc<Accurate>>>,
    trocr: Mutex<Option<Arc<trocr::TrOcr>>>,
}

/// The larger models, those of them that are installed.
struct Accurate {
    detector: Option<det::Detector>,
    main: Option<Arc<rec::Recognizer>>,
}

fn load_model(p: &Path) -> Result<rten::Model, OcrError> {
    rten::Model::load_file(p).map_err(|e| OcrError::Load(p.display().to_string(), e.to_string()))
}

/// A recognition model and its character list: PaddleOCR's `inference.yml`, or a `.txt` list of
/// one character a line.
fn load_recognizer(onnx: &Path, list: &Path) -> Result<rec::Recognizer, OcrError> {
    let text = std::fs::read_to_string(list).map_err(|e| OcrError::Load(list.display().to_string(), e.to_string()))?;
    let dict = if list.extension().is_some_and(|e| e == "txt") { rec::parse_list(&text) } else { rec::parse_dict(&text) };
    let dict = dict.map_err(|e| OcrError::Load(list.display().to_string(), e))?;
    Ok(rec::Recognizer::new(load_model(onnx)?, dict))
}

/// A part of a line: the line's number and the part's span (fractions along its cut).
type Part = (usize, (f32, f32));
/// A list of letters ([`Ocr::list_letters`]): its line, its letters' spans and its script.
type ListJob = (usize, Vec<(f32, f32)>, mixed::Writing);
/// A stretch of a line with runs of one letter ([`Ocr::accent_runs`]): its line, its span and the
/// letters of each run in it.
type RunJob = (usize, (f32, f32), Vec<Vec<(f32, f32)>>);
/// A word of katakana cut into half-cell slots ([`Ocr::half_kana`]): its line, its ink, the slots.
type SlotJob = (usize, (f32, f32), Vec<(f32, f32)>);
/// Words, each its glyphs.
type Words = Vec<Vec<rec::Glyph>>;

/// Doubtful parts of lines every other model reads, a round at a time, before the rest are read
/// only by those that won some ([`Ocr::merge_parts`]).
const MIX_SAMPLE: usize = 4;
/// A page with at least this many words read in scripts its model doesn't own is a page of
/// mixed scripts: its unsure words are read again too, as on a page whose language is detected.
const MIXED_PAGE: usize = 2;
/// How far past the end of a line blanks typed as underscores are looked for ([`Ocr::fill_ins`]),
/// in line heights, how much room there must be (line heights), how surely a mark between them must
/// be read, and the most underscores in one run.
const FILL_REACH: f32 = 30.0;
/// Half-width katakana slots a word may be cut into ([`Ocr::half_kana`]), and how surely each must
/// read.
const HALF_KANA_MAX: usize = 16;
const HALF_KANA_MIN: f32 = 0.6;
/// The side bearing of a letter, roughly (ems), for the width of a word's ink ([`line_em`]).
const SIDE_BEARING: f32 = 0.05;
const MIN_FILL: f32 = 1.0;
const FILL_MARK_MIN: f32 = 0.6;
const MAX_UNDERSCORES: usize = 200;
/// How much paper (a fraction of the line height) a letter read alone gets the second time
/// ([`Ocr::read_alone`]).
const ALONE_PAD: f32 = 0.1;
/// How much surer a list must read letter by letter to replace the line as mixed ([`Ocr::letters`]).
const LIST_MARGIN: f32 = 0.02;
/// At most this many rounds of samples ([`Ocr::merge_parts`]).
const MIX_ROUNDS: usize = 6;
/// Lines [`AUTO`] reads with every model to tell which script a page is in (the widest), and how
/// much of each: its middle, this many line heights long (a few words tell a script as well as
/// a whole line, at a fraction of the cost with eleven models).
const AUTO_SAMPLE: usize = 6;
const AUTO_HEIGHTS: f32 = 14.0;
/// How sure the main model must read a line for [`AUTO`] to try only the packs of scripts
/// whose letters pass for Latin ones (Cyrillic and Greek) on a page it reads so.
const AUTO_SURE: f32 = 0.9;
/// How many of the sample lines the packs of those scripts read on such a page.
const LOOK_ALIKE_SAMPLE: usize = 3;
/// The script packs [`AUTO`] tries, in order: on a tie the earlier wins, so Russian, Ukrainian
/// and Belarusian come before the other Cyrillic alphabets.
const AUTO_ORDER: [Script; 10] = [
    Script::EastSlavic,
    Script::Cyrillic,
    Script::Korean,
    Script::Arabic,
    Script::Devanagari,
    Script::Thai,
    Script::Tamil,
    Script::Telugu,
    Script::Greek,
    Script::Hebrew,
];

impl Ocr {
    pub fn load(models: &Models) -> Result<Ocr, OcrError> {
        let detector = det::Detector::new(load_model(&models.detection)?);
        let main = load_recognizer(&models.recognition, &models.dir.join(RECOGNITION_DICT))?;
        Ok(Ocr {
            models: models.clone(),
            detector,
            main: Arc::new(main),
            packs: Mutex::new(HashMap::new()),
            accurate: Mutex::new(None),
            trocr: Mutex::new(None),
        })
    }

    /// Load the models found by [`Models::find`].
    pub fn find() -> Result<Ocr, OcrError> {
        Self::load(&Models::find().ok_or(OcrError::NoModels)?)
    }

    pub fn models(&self) -> &Models {
        &self.models
    }

    fn recognizer(&self, script: Script) -> Result<Arc<rec::Recognizer>, OcrError> {
        if script == Script::Main {
            return Ok(self.main.clone());
        }
        let mut packs = self.packs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = packs.get(&script) {
            return Ok(r.clone());
        }
        let name = LANGUAGES.iter().find(|(c, _)| self::script(c) == Some(script)).map_or("this language", |l| l.1);
        let (onnx, yml) = self.models.recognizer(script).ok_or_else(|| OcrError::NoLanguageModel(name.to_string()))?;
        let mut r = load_recognizer(&onnx, &yml)?;
        if script.word_by_word() {
            r = r.word_by_word();
        }
        let r = Arc::new(r);
        packs.insert(script, r.clone());
        Ok(r)
    }

    fn accurate(&self) -> Result<Arc<Accurate>, OcrError> {
        let mut slot = self.accurate.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(a) = slot.as_ref() {
            return Ok(a.clone());
        }
        let (det, rec) = self.models.accurate();
        if det.is_none() && rec.is_none() {
            return Err(OcrError::NoAccurateModels);
        }
        let detector = det.map(|p| load_model(&p).map(det::Detector::new)).transpose()?;
        let main = rec.map(|(onnx, yml)| load_recognizer(&onnx, &yml).map(Arc::new)).transpose()?;
        let a = Arc::new(Accurate { detector, main });
        *slot = Some(a.clone());
        Ok(a)
    }

    /// Load (once) the offline TrOCR handwriting recognizer when installed beside the OCR models.
    fn trocr(&self) -> Result<Option<Arc<trocr::TrOcr>>, OcrError> {
        if !self.models.has_handwriting() {
            return Ok(None);
        }
        let mut slot = self.trocr.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = slot.as_ref() {
            return Ok(Some(t.clone()));
        }
        let loaded = Arc::new(trocr::TrOcr::load(&self.models.dir).map_err(|e| OcrError::Load(TROCR_ENCODER_MODEL.into(), e))?);
        *slot = Some(loaded.clone());
        Ok(Some(loaded))
    }

    /// Dedicated offline Handwriting Extraction pipeline:
    /// 1. Chromatic ink enhancement & descender-preserving ruled-line suppression.
    /// 2. Handwriting-tuned DBNet line detection.
    /// 3. Per-line handwritten vs. printed classification & pen-style measurement.
    /// 4. Hybrid PP-OCRv6 + TrOCR-small-handwritten word-aligned ensemble fusion.
    /// 5. Optional transparent RGBA foreground ink extraction and smooth Bézier ink vectorization.
    pub fn recognize_handwriting(&self, pixels: &[u8], width: u32, height: u32, options: &HandwritingOptions) -> Result<HandwritingPage, OcrError> {
        let orig = image::Rgb::new(pixels, width, height).ok_or(OcrError::EmptyImage)?;
        let (clean, dark_map, rules_suppressed) = handwriting::preprocess_handwriting(&orig, options.enhance_chromatic_ink, options.suppress_rules);

        let max_side = clean.width().max(clean.height()).max(1) as f32;
        let scale = if max_side > 2048.0 { 2048.0 / max_side } else { 1.0 };
        let raw_boxes = self.detector.detect_with_params(&clean, scale, &handwriting::HANDWRITING_DB_PARAMS).map_err(OcrError::Recognize)?;
        let boxes = det::merge_colinear_fragments(handwriting::dedup_overlapping_boxes(raw_boxes));
        let crops: Vec<rec::Crop> = boxes.iter().map(rec::Crop::new).collect();

        let chosen_script = if options.language == AUTO {
            Script::Main
        } else {
            script(&options.language).ok_or_else(|| OcrError::UnknownLanguage(options.language.clone()))?
        };
        let recognizer = if chosen_script == Script::Main { self.main.clone() } else { self.recognizer(chosen_script)? };
        let mut reads = recognizer.read(&clean, &crops).map_err(OcrError::Recognize)?;
        for r in &mut reads {
            rec::split_at_gaps_on(r, None);
            rec::add_full_stops(r);
            rec::spaced_dashes(r);
        }

        let trocr_engine = if options.use_trocr_fusion && chosen_script == Script::Main { self.trocr()? } else { None };
        let mut trocr_used = false;

        let mut hw_lines: Vec<HandwritingLine> = Vec::with_capacity(reads.len());
        for (line_read, crop) in reads.iter().zip(&crops) {
            if !rec::kept(line_read) {
                continue;
            }
            let (pp_words, _rtl) = rec::words_dir(&line_read.glyphs, crop, chosen_script.rtl());
            if pp_words.is_empty() {
                continue;
            }
            let ppocr_text = Line { words: pp_words.clone() }.text();
            let style = handwriting::classify_line_style(&orig, &dark_map, crop);
            let mean_pp_conf = pp_words.iter().map(|w| w.confidence).sum::<f32>() / pp_words.len().max(1) as f32;
            let run_trocr = options.force_all_handwritten || style.kind == ScriptKind::Handwritten || mean_pp_conf < 0.94;

            let (words, trocr_text) = if run_trocr
                && let Some(tr) = trocr_engine.as_ref()
                && let Ok(tr_line) = tr.recognize_crop(&clean, crop)
                && !tr_line.words.is_empty()
            {
                trocr_used = true;
                let fused = handwriting::fuse_ppocr_and_trocr(&pp_words, &tr_line);
                (fused, Some(tr_line.text))
            } else {
                (pp_words, None)
            };

            hw_lines.push(HandwritingLine { line: Line { words }, style, ppocr_text, trocr_text });
        }

        // Order lines in clean top-to-bottom, left-to-right reading order.
        hw_lines.sort_by(|a, b| {
            let ay = a.line.words.first().map_or(0.0, |w| (w.rect[1] + w.rect[3]) * 0.5);
            let by = b.line.words.first().map_or(0.0, |w| (w.rect[1] + w.rect[3]) * 0.5);
            let ah = a.line.words.first().map_or(16.0, |w| (w.rect[3] - w.rect[1]).max(8.0));
            if (ay - by).abs() < ah * 0.55 {
                let ax = a.line.words.first().map_or(0.0, |w| w.rect[0]);
                let bx = b.line.words.first().map_or(0.0, |w| w.rect[0]);
                ax.total_cmp(&bx)
            } else {
                ay.total_cmp(&by)
            }
        });

        let ink_layer = if options.extract_ink_layer { handwriting::extract_ink_layer(pixels, width, height, options.suppress_rules) } else { None };
        let vector_contours = if options.vectorize_ink { handwriting::vectorize_from_dark_map(&orig, &dark_map) } else { Vec::new() };

        Ok(HandwritingPage { lines: hw_lines, width, height, trocr_used, rules_suppressed, ink_layer, vector_contours })
    }

    /// Recognise the text in an RGBA (or RGB, or grey) image, `width` × `height` pixels, as
    /// English (or any language the main model reads).
    pub fn recognize(&self, pixels: &[u8], width: u32, height: u32) -> Result<Vec<Line>, OcrError> {
        self.recognize_language(pixels, width, height, "en")
    }

    /// Recognise the text in an image whose text is in `language` (a code from [`LANGUAGES`], or
    /// [`AUTO`]), with the default [`Options`].
    pub fn recognize_language(&self, pixels: &[u8], width: u32, height: u32, language: &str) -> Result<Vec<Line>, OcrError> {
        Ok(self.recognize_page(pixels, width, height, &Options::language(language))?.lines)
    }

    /// Recognise the text in an image as `options` say.
    pub fn recognize_page(&self, pixels: &[u8], width: u32, height: u32, options: &Options) -> Result<Page, OcrError> {
        let auto = options.language == AUTO;
        let chosen = if auto { None } else { Some(script(&options.language).ok_or_else(|| OcrError::UnknownLanguage(options.language.clone()))?) };
        let accurate = if options.accurate { Some(self.accurate()?) } else { None };
        let detector = accurate.as_ref().and_then(|a| a.detector.as_ref()).unwrap_or(&self.detector);
        let main = accurate.as_ref().and_then(|a| a.main.clone()).unwrap_or_else(|| self.main.clone());
        let given = image::Rgb::new(pixels, width, height).ok_or(OcrError::EmptyImage)?;
        let orientation = if options.preprocess.orient {
            let reader = match chosen {
                Some(s) if s != Script::Main => self.recognizer(s)?,
                _ => main.clone(),
            };
            let others = || -> Result<Vec<Arc<rec::Recognizer>>, OcrError> {
                if chosen.is_some() {
                    return Ok(Vec::new());
                }
                AUTO_ORDER.into_iter().filter(|s| self.models.recognizer(*s).is_some()).map(|s| self.recognizer(s)).collect()
            };
            orientation(&given, detector, &reader, others)?
        } else {
            0
        };
        let turned = if orientation == 0 { None } else { given.turned(orientation, prep::MAX_PIXELS) };
        let orientation = if turned.is_some() { orientation } else { 0 };
        let original = turned.unwrap_or(given);
        let (img, rotation, skew) = cleaned(&original, &options.preprocess);
        let img = img.as_ref().unwrap_or(&original);
        // Fast coarse detection capped at 1920 px on large 300+ dpi scans (~1.8× faster CNN than
        // 2560 px on body text), followed by native 1:1 refinement on any small-print bands.
        let max_side = img.width().max(img.height()).max(1) as f32;
        let coarse_scale = if max_side > 1920.0 { 1920.0 / max_side } else { 1.0 };
        let mut boxes = detector.detect(img, coarse_scale).map_err(OcrError::Recognize)?;
        if options.preprocess.upscale && !boxes.is_empty() {
            boxes = detector.refine_small_print(img, boxes, coarse_scale).map_err(OcrError::Recognize)?;
        }
        let crops: Vec<rec::Crop> = boxes.iter().map(rec::Crop::new).collect();
        // A page the main model reads surely (detected Latin or CJK) is read as one in a
        // language chosen for it would be: the doubtful parts of its lines only, not all.
        let (script, sure) = match chosen {
            Some(s) => (s, false),
            None => self.detect_script(img, &crops, &main)?,
        };
        let recognizer = if script == Script::Main { main.clone() } else { self.recognizer(script)? };
        let mut reads: Vec<rec::Settled> = recognizer.read(img, &crops).map_err(OcrError::Recognize)?.into_iter().map(rec::Settled::Script).collect();
        if script != Script::Main && options.second_opinion {
            // The parts of lines worth a second look, each read by the main model on its own
            // (a whole line of another script makes it read nothing at all).
            let mut parts: Vec<(usize, (f32, f32))> = Vec::new();
            for (i, r) in reads.iter().enumerate() {
                if let rec::Settled::Script(l) = r {
                    parts.extend(rec::second_look(l).into_iter().map(|span| (i, span)));
                }
            }
            let sub: Vec<rec::Crop> = parts.iter().filter_map(|(i, (a, b))| crops.get(*i).map(|c| c.sub(*a, *b))).collect();
            let seconds = main.read(img, &sub).map_err(OcrError::Recognize)?;
            let mut by_line: HashMap<usize, Vec<rec::Part>> = HashMap::new();
            for ((i, span), read) in parts.into_iter().zip(seconds) {
                by_line.entry(i).or_default().push((span, read));
            }
            for (i, line_parts) in by_line {
                if let Some(slot) = reads.get_mut(i) {
                    let settled = match &*slot {
                        rec::Settled::Script(first) => rec::settle(first, &rec::join_parts(&line_parts)),
                        other => other.clone(),
                    };
                    *slot = settled;
                }
            }
        }
        let mut reads: Vec<rec::LineRead> = reads
            .into_iter()
            .map(|r| match r {
                rec::Settled::Script(l) | rec::Settled::Main(l) => l,
            })
            .collect();
        // Lists of single letters ("ß æ œ ø å"): each letter is a part of its own when other models
        // read the line again.
        let lists: Vec<Vec<(f32, f32)>> = reads.iter().map(rec::letter_list).collect();
        if options.mixed_scripts {
            // Words read unsurely are read again by the other models where the language was
            // detected (unless the main model read the page surely), and on a page with words in
            // scripts the page's model does not own ([`MIXED_PAGE`]): only on pages in a script
            // whose letters pass for another's (on a Tamil page the other packs read the strokes of
            // unsure Tamil words as letters of their own).
            let lookalike = matches!(script, Script::Main | Script::Greek | Script::Cyrillic | Script::EastSlavic);
            let installed = self.installed();
            let foreign_words = reads
                .iter()
                .flat_map(|l| l.glyphs.split(|g| g.text.trim().is_empty()))
                .filter(|w| {
                    // (Latin words on a Cyrillic or Greek page are words of their own: "Windows".)
                    mixed::writing_of(w.iter().map(|g| g.text.as_str()))
                        .is_some_and(|wr| !mixed::owners(wr, &installed).contains(&script) && (script == Script::Main || wr != mixed::Writing::Latin))
                })
                .count();
            let mixed_page = foreign_words >= MIXED_PAGE;
            let eager = ((auto && !sure) || mixed_page) && lookalike;
            self.mix(img, &crops, &mut reads, &lists, script, &main, eager)?;
        }
        self.list_letters(img, &crops, &mut reads, &main)?;
        // Spaces blur, compression or low resolution closed up, where the paper between the
        // words is still there.
        let cell = rec::cell_width(&reads);
        if let Some(cell) = cell {
            self.half_kana(img, &crops, &mut reads, &main, cell)?;
        }
        let mut page_spaces: Vec<usize> = reads.iter().flat_map(rec::read_spaces).collect();
        page_spaces.sort_unstable();
        let page_space = page_spaces.get(page_spaces.len() / 2).map(|&s| s as f32);
        for r in &mut reads {
            if let Some(cell) = cell {
                rec::cell_widths(r, cell);
            }
            rec::split_at_gaps_on(r, page_space);
            rec::add_full_stops(r);
            rec::join_vowel_signs(r);
            rec::check_boxes(r);
            rec::cjk_stops(r);
            rec::thai_digits(r);
            rec::tamil_digits(r);
            rec::spaced_dashes(r);
        }
        self.fill_ins(img, &crops, &mut reads, &main)?;
        let (mut rtl_lines, mut ltr_lines) = (0usize, 0usize);
        let lines: Vec<Line> = reads
            .iter()
            .zip(&crops)
            .filter(|(line, _)| rec::kept(line))
            .map(|(line, crop)| {
                let (words, rtl) = rec::words_dir(&line.glyphs, crop, script.rtl());
                if rtl {
                    rtl_lines += 1;
                } else {
                    ltr_lines += 1;
                }
                Line { words }
            })
            .collect();
        let rtl = if rtl_lines == ltr_lines { script.rtl() } else { rtl_lines > ltr_lines };
        // Ordered on the straightened page, then placed back on the original.
        let mut lines = reading_order(lines, rtl);
        if let Some(rot) = rotation {
            for w in lines.iter_mut().flat_map(|l| &mut l.words) {
                w.rect = rot.source_rect(w.rect);
            }
        }
        // Back onto the image as given.
        if orientation != 0 {
            let (tw, th) = (original.width() as f32, original.height() as f32);
            for w in lines.iter_mut().flat_map(|l| &mut l.words) {
                w.rect = unturn(w.rect, orientation, tw, th);
            }
        }
        Ok(Page { lines, script: Some(script), skew, orientation })
    }

    /// Letters read alone by `r` with only the classes `mask` allows: each letter (a line and its
    /// span) read twice, with the paper its span has around it and with a little more (a letter
    /// whose accent blurred reads better in one or the other), and the surer glyph of the two kept.
    fn read_alone(
        r: &rec::Recognizer,
        img: &image::Rgb,
        crops: &[rec::Crop],
        lines: &[rec::LineRead],
        letters: &[Part],
        mask: &[bool],
    ) -> Result<Vec<Option<(String, f32)>>, OcrError> {
        // Both cuts of each letter whose line has one.
        let cuts: Vec<Option<(rec::Crop, rec::Crop)>> = letters
            .iter()
            .map(|&(i, (a, b))| {
                let pad = lines.get(i).map_or(0.0, |l| ALONE_PAD * rec::HEIGHT as f32 / l.ink.len().max(1) as f32);
                crops.get(i).map(|c| (c.sub(a, b), c.sub(a - pad, b + pad)))
            })
            .collect();
        let tight: Vec<rec::Crop> = cuts.iter().flatten().map(|c| c.0).collect();
        let loose: Vec<rec::Crop> = cuts.iter().flatten().map(|c| c.1).collect();
        let best = |l: &rec::LineRead| {
            l.glyphs.iter().filter(|g| !g.text.trim().is_empty()).max_by(|x, y| x.prob.total_cmp(&y.prob)).map(|g| (g.text.clone(), g.prob))
        };
        let a = r.read_allowed(img, &tight, mask).map_err(OcrError::Recognize)?;
        let b = r.read_allowed(img, &loose, mask).map_err(OcrError::Recognize)?;
        let mut reads = a.iter().zip(&b).map(|(x, y)| match (best(x), best(y)) {
            (Some(x), Some(y)) => Some(if y.1 > x.1 { y } else { x }),
            (x, y) => x.or(y),
        });
        Ok(cuts.iter().map(|c| c.as_ref().and_then(|_| reads.next().flatten())).collect())
    }

    /// Lists of single letters settled letter by letter ([`lists`]): each letter of a list a word of
    /// its own, read once more alone by the model of the line's script in that script's letters.
    fn list_letters(&self, img: &image::Rgb, crops: &[rec::Crop], lines: &mut [rec::LineRead], main: &Arc<rec::Recognizer>) -> Result<(), OcrError> {
        let installed = self.installed();
        // Each list: its line, its letters' spans, its script.
        let jobs: Vec<ListJob> = lines
            .iter()
            .enumerate()
            .filter_map(|(i, l)| {
                let spans = lists::read_as_list(l, &rec::letter_list(l));
                if spans.is_empty() {
                    return None;
                }
                Some((i, spans, lists::script(l)?))
            })
            .collect();
        if jobs.is_empty() {
            return Ok(());
        }
        // Each letter read alone, a script at a time.
        let mut alone: HashMap<(usize, usize), (String, f32)> = HashMap::new();
        for w in [mixed::Writing::Latin, mixed::Writing::Greek, mixed::Writing::Cyrillic] {
            let letters: Vec<(usize, usize, (f32, f32))> =
                jobs.iter().filter(|j| j.2 == w).flat_map(|(i, spans, _)| spans.iter().enumerate().map(move |(k, s)| (*i, k, *s))).collect();
            let Some(&model) = mixed::owners(w, &installed).first() else { continue };
            if letters.is_empty() {
                continue;
            }
            let r = if model == Script::Main { main.clone() } else { self.recognizer(model)? };
            let mask = r.mask(|s| lists::allowed(s, w));
            let parts: Vec<Part> = letters.iter().map(|&(i, _, span)| (i, span)).collect();
            let reads = Self::read_alone(&r, img, crops, lines, &parts, &mask)?;
            for ((i, k, _), read) in letters.iter().zip(reads) {
                if let Some(read) = read {
                    alone.insert((*i, *k), read);
                }
            }
        }
        for (i, spans, w) in &jobs {
            let Some(line) = lines.get_mut(*i) else { continue };
            for (k, &(a, b)) in spans.iter().enumerate() {
                let current: Vec<rec::Glyph> = line.glyphs.iter().filter(|g| (a..=b).contains(&((g.fu0 + g.fu1) / 2.0))).cloned().collect();
                let read = alone.get(&(*i, k));
                let mid = (a + b) / 2.0;
                let word = match lists::choose(&current, read.map(|(t, p)| (t.as_str(), *p)), *w) {
                    Some(t) => {
                        let prob = read.filter(|r| r.0 == t).map_or(0.9, |r| r.1);
                        vec![rec::Glyph { text: t, fu0: mid - 1e-3, fu1: mid + 1e-3, prob }]
                    }
                    None => current.into_iter().filter(|g| !g.text.trim().is_empty()).collect(),
                };
                // A word of its own (a list letter run together with the next is cut apart).
                *line = mixed::rebuild(line, (a, b), &[word]);
            }
        }
        self.accent_runs(img, crops, lines, main)
    }

    /// Runs of one Latin letter with different accents ("ÀÁÂÃÄÅ", [`lists::accent_run`]) read
    /// letter by letter: the ink of such a word and the unread ink next to it, cut into runs at the
    /// gaps in it ([`lists::letter_groups`]: a line model may read two runs side by side as one
    /// word, a run as one of its letters, or skip one), and each letter read alone by the main
    /// model in Latin letters ([`lists::settle_run`]).
    fn accent_runs(&self, img: &image::Rgb, crops: &[rec::Crop], lines: &mut [rec::LineRead], main: &Arc<rec::Recognizer>) -> Result<(), OcrError> {
        // Each stretch of a line with such words: its line, its span and its runs' letters.
        let mut jobs: Vec<RunJob> = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            let words = rec::word_ranges(&l.glyphs);
            let unread = rec::unread_ink(l);
            // Where a model places a glyph varies by about a third of the line height.
            let tol = 0.3 * rec::HEIGHT as f32 / l.ink.len().max(1) as f32;
            let mut regions: Vec<(f32, f32)> = Vec::new();
            for (k, &(a, b)) in words.iter().enumerate() {
                let glyphs = l.glyphs.get(a..b).unwrap_or(&[]);
                let text: String = glyphs.iter().map(|g| g.text.as_str()).collect();
                let (Some(first), Some(last)) = (glyphs.first(), glyphs.last()) else { continue };
                if !lists::accent_run(&text) {
                    continue;
                }
                // The word's ink, and ink nothing was read in next to it (the rest of a run read as
                // one of its letters, a run skipped), but not past the letters read either side.
                let left = k.checked_sub(1).and_then(|p| words.get(p)).and_then(|&(_, e)| l.glyphs.get(e.checked_sub(1)?)).map_or(0.0, |g| g.fu1);
                let right = words.get(k + 1).and_then(|&(s, _)| l.glyphs.get(s)).map_or(1.0, |g| g.fu0);
                let mut r = ((first.fu0 - tol).max(left), (last.fu1 + tol).min(right));
                for u in &unread {
                    if u.0 <= r.1 && u.1 >= r.0 {
                        r = (r.0.min(u.0).max(left), r.1.max(u.1).min(right));
                    }
                }
                match regions.last_mut() {
                    Some(last) if r.0 <= last.1 => last.1 = last.1.max(r.1),
                    _ => regions.push(r),
                }
            }
            for region in regions {
                let groups = lists::letter_groups(l, region);
                if groups.iter().any(|g| g.len() >= 2) {
                    jobs.push((i, region, groups));
                }
            }
        }
        if jobs.is_empty() {
            return Ok(());
        }
        let mask = main.mask(|s| lists::allowed(s, mixed::Writing::Latin));
        let parts: Vec<Part> =
            jobs.iter().flat_map(|(i, _, groups)| groups.iter().filter(|g| g.len() >= 2).flatten().map(move |s| (*i, *s))).collect();
        let mut reads = Self::read_alone(main, img, crops, lines, &parts, &mask)?.into_iter();
        let mut settled: Vec<(usize, (f32, f32), Words)> = Vec::new();
        for (i, region, groups) in &jobs {
            let Some(line) = lines.get(*i) else { continue };
            let inside = |(x0, x1): (f32, f32)| -> Vec<rec::Glyph> {
                line.glyphs.iter().filter(|g| !g.text.trim().is_empty() && (x0..=x1).contains(&((g.fu0 + g.fu1) / 2.0))).cloned().collect()
            };
            let spans: Vec<(f32, f32)> = groups.iter().map(|g| (g.first().map_or(0.0, |s| s.0), g.last().map_or(0.0, |s| s.1))).collect();
            // What was read between the runs stays.
            let mut words: Vec<Vec<rec::Glyph>> = inside(*region)
                .into_iter()
                .filter(|g| !spans.iter().any(|(a, b)| (*a..=*b).contains(&((g.fu0 + g.fu1) / 2.0))))
                .map(|g| vec![g])
                .collect();
            let mut changed = false;
            for (blobs, &span) in groups.iter().zip(&spans) {
                let current = inside(span);
                if blobs.len() < 2 {
                    words.push(current);
                    continue;
                }
                let alone: Vec<Option<(String, f32)>> = blobs.iter().map(|_| reads.next().flatten()).collect();
                let Some(new) = lists::settle_run(&current, &alone) else {
                    words.push(current);
                    continue;
                };
                changed = true;
                let mut word: Vec<rec::Glyph> = new
                    .into_iter()
                    .zip(blobs.iter().zip(&alone))
                    .map(|(t, ((a, b), read))| {
                        let mid = (a + b) / 2.0;
                        rec::Glyph { text: t, fu0: mid - 1e-3, fu1: mid + 1e-3, prob: read.as_ref().map_or(0.9, |r| r.1) }
                    })
                    .collect();
                // Punctuation read with the run stays.
                word.extend(current.into_iter().filter(|g| !g.text.chars().any(char::is_alphabetic)));
                word.sort_by(|x, y| x.fu0.total_cmp(&y.fu0));
                words.push(word);
            }
            if changed {
                words.sort_by(|x, y| x.first().map_or(0.0, |g| g.fu0).total_cmp(&y.first().map_or(0.0, |g| g.fu0)));
                settled.push((*i, *region, words));
            }
        }
        for (i, span, words) in settled {
            if let Some(line) = lines.get_mut(i) {
                *line = mixed::rebuild(line, span, &words);
            }
        }
        Ok(())
    }

    /// Blanks typed as underscores after a line ([`fill`]), added to its reading: each run of
    /// underscores as many as fit its length at the line's font size (an underscore is as wide as
    /// in Helvetica, the em measured from the line's own text), the marks between runs as the main
    /// model reads them, set off by spaces where the paper between is as wide as a gap between
    /// words.
    fn fill_ins(&self, img: &image::Rgb, crops: &[rec::Crop], lines: &mut [rec::LineRead], main: &Arc<rec::Recognizer>) -> Result<(), OcrError> {
        let h = rec::HEIGHT as f32;
        let mut marks: Vec<rec::Crop> = Vec::new();
        // Each line's pieces: the strip, where it starts and ends along the line, the pieces.
        let mut found: Vec<(usize, rec::Crop, f32, f32, Vec<fill::Piece>)> = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            let Some(crop) = crops.get(i) else { continue };
            let (lu, lv) = crop.lengths();
            if !crop.along_text() || !l.glyphs.iter().any(|g| g.text.chars().any(char::is_alphanumeric)) || lu <= 0.0 {
                continue;
            }
            // Up to the next line box along the same baseline, at most FILL_REACH line heights.
            let mut end = 1.0 + FILL_REACH * lv / lu;
            for (j, other) in crops.iter().enumerate() {
                if j == i {
                    continue;
                }
                let (a, b) = crop.project(other.point(0.0, 0.5));
                if (0.0..=1.0).contains(&b) && a > 1.0 {
                    end = end.min(a);
                }
            }
            // From just after the last character read (the line's box may reach over the start
            // of the blank).
            let Some(last) = l.glyphs.iter().rev().find(|g| !g.text.trim().is_empty()) else { continue };
            let start = (last.fu1 + 0.15 * lv / lu).min(1.0);
            if (end - start) * lu < MIN_FILL * lv {
                continue;
            }
            let strip = crop.beyond(start, end);
            let mut bottoms: Vec<u8> = l.rows.iter().filter(|r| r.0 <= r.1).map(|r| r.1).collect();
            bottoms.sort_unstable();
            let Some(&base) = bottoms.get(bottoms.len() / 2) else { continue };
            let pieces = fill::pieces(&rec::lumas(img, &strip), strip.width, usize::from(base));
            if pieces.is_empty() {
                continue;
            }
            for p in &pieces {
                if let fill::Piece::Mark { from, to } = *p {
                    let w = strip.width as f32;
                    let pad = 0.15 * h;
                    marks.push(strip.sub((from as f32 - pad) / w, (to as f32 + pad) / w));
                }
            }
            found.push((i, strip, start, end, pieces));
        }
        if found.is_empty() {
            return Ok(());
        }
        // Marks between blanks are punctuation (a slash, a hyphen), not letters or digits.
        let mask = main.mask(|s| s.chars().count() == 1 && s.chars().all(|c| !c.is_alphanumeric() && !c.is_whitespace()));
        let mut read = main.read_allowed(img, &marks, &mask).map_err(OcrError::Recognize)?.into_iter();
        let underscore = helvetica_width("_", 1.0) as f32;
        // Lines with few words take the page's em, measured on lines with more.
        let mut page_ems: Vec<f32> = lines.iter().filter_map(line_em).filter(|e| e.1 >= 3).map(|e| e.0).collect();
        page_ems.sort_by(f32::total_cmp);
        let page_em = page_ems.get(page_ems.len() / 2).copied();
        for (i, strip, start, end, pieces) in found {
            let Some(line) = lines.get_mut(i) else { continue };
            let em = match (line_em(line), page_em) {
                (Some((e, n)), _) if n >= 3 => e,
                (_, Some(p)) => p,
                (Some((e, _)), None) => e,
                (None, None) => continue,
            };
            // Where the ink of the last character read ends.
            let Some(glyph) = line.glyphs.iter().rev().find(|g| !g.text.trim().is_empty()) else { continue };
            let from_x = (((glyph.fu0 + glyph.fu1) / 2.0) * line.ink.len() as f32).max(0.0) as usize;
            let last = (from_x..line.ink.len()).find(|&x| line.ink.get(x).is_none_or(|d| *d < 0.5)).unwrap_or(line.ink.len());
            // The strip's start, in pixels of the cut.
            let offset = start * line.ink.len() as f32;
            let w = strip.width as f32;
            let at = |x: usize| start + (end - start) * x as f32 / w;
            let space = |x: f32| rec::Glyph { text: " ".into(), fu0: x, fu1: x, prob: 1.0 };
            // Paper from the line's last ink to the strip's start, in pixels of the cut.
            let mut prev = last as f32 - offset;
            for p in pieces {
                let (from, to, text, prob) = match p {
                    fill::Piece::Rule { from, to } => {
                        let n = ((to - from) as f32 / (underscore * em)).round().max(1.0) as usize;
                        (from, to, "_".repeat(n.min(MAX_UNDERSCORES)), 0.9)
                    }
                    fill::Piece::Mark { from, to } => {
                        let Some(r) = read.next() else { continue };
                        let t: String = r.glyphs.iter().filter(|g| !g.text.trim().is_empty()).map(|g| g.text.as_str()).collect();
                        if t.is_empty() || r.confidence < FILL_MARK_MIN {
                            prev = to as f32;
                            continue;
                        }
                        (from, to, t, r.confidence)
                    }
                };
                // Half a space or more of paper: a space (none in "£____").
                if from as f32 - prev >= 0.5 * helvetica_width(" ", 1.0) as f32 * em {
                    line.glyphs.push(space(at(from)));
                }
                line.glyphs.push(rec::Glyph { text, fu0: at(from), fu1: at(to), prob });
                prev = to as f32;
            }
        }
        Ok(())
    }

    /// Half-width katakana a line model read fewer of, as full-width ones ("アウ" over the ink of
    /// "ｱｲｳｴｵ"): where a word of katakana has more ink than its characters fill at full width, the
    /// ink (with the unread ink next to it) is cut into half-cell slots ([`rec::cell_width`]) and
    /// each read alone by the main model in katakana; when every slot reads surely, the word is
    /// those katakana in their half-width forms.
    fn half_kana(
        &self,
        img: &image::Rgb,
        crops: &[rec::Crop],
        lines: &mut [rec::LineRead],
        main: &Arc<rec::Recognizer>,
        cell: f32,
    ) -> Result<(), OcrError> {
        let half = cell / 2.0;
        let mut jobs: Vec<SlotJob> = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            let w = l.ink.len() as f32;
            if w <= 0.0 {
                continue;
            }
            let unread = rec::unread_ink(l);
            let words = rec::word_ranges(&l.glyphs);
            for (k, &(a, b)) in words.iter().enumerate() {
                let glyphs = l.glyphs.get(a..b).unwrap_or(&[]);
                let (Some(first), Some(last)) = (glyphs.first(), glyphs.last()) else { continue };
                if !glyphs.iter().all(|g| g.text.chars().count() == 1 && g.text.chars().all(rec::katakana)) {
                    continue;
                }
                let left = k.checked_sub(1).and_then(|p| words.get(p)).and_then(|&(_, e)| l.glyphs.get(e.checked_sub(1)?)).map_or(0.0, |g| g.fu1);
                let right = words.get(k + 1).and_then(|&(s, _)| l.glyphs.get(s)).map_or(1.0, |g| g.fu0);
                let mut r = ((first.fu0 - half / w).max(left), (last.fu1 + half / w).min(right));
                for u in &unread {
                    if u.0 <= r.1 && u.1 >= r.0 {
                        r = (r.0.min(u.0).max(left), r.1.max(u.1).min(right));
                    }
                }
                let dark: Vec<usize> = ((r.0 * w) as usize..(r.1 * w) as usize).filter(|&x| l.ink.get(x).is_some_and(|d| *d >= 0.5)).collect();
                let (Some(&x0), Some(&x1)) = (dark.first(), dark.last()) else { continue };
                let extent = (x1 + 1 - x0) as f32;
                let slots = (extent / half).round() as usize;
                // More ink than the characters read fill at full width.
                if slots <= glyphs.len() * 2 || slots > HALF_KANA_MAX {
                    continue;
                }
                let step = extent / slots as f32;
                let spans: Vec<(f32, f32)> =
                    (0..slots).map(|s| ((x0 as f32 + s as f32 * step) / w, (x0 as f32 + (s + 1) as f32 * step) / w)).collect();
                jobs.push((i, (x0 as f32 / w, (x1 + 1) as f32 / w), spans));
            }
        }
        if jobs.is_empty() {
            return Ok(());
        }
        let mask = main.mask(|s| s.chars().count() == 1 && s.chars().all(rec::katakana));
        let parts: Vec<Part> = jobs.iter().flat_map(|(i, _, spans)| spans.iter().map(move |s| (*i, *s))).collect();
        let mut reads = Self::read_alone(main, img, crops, lines, &parts, &mask)?.into_iter();
        for (i, span, spans) in jobs {
            let alone: Vec<Option<(String, f32)>> = spans.iter().map(|_| reads.next().flatten()).collect();
            let Some(line) = lines.get_mut(i) else { continue };
            let sure = alone.iter().all(|a| a.as_ref().is_some_and(|(_, p)| *p >= HALF_KANA_MIN));
            if !sure {
                continue;
            }
            let word: Vec<rec::Glyph> = spans
                .iter()
                .zip(&alone)
                .filter_map(|(&(a, b), r)| {
                    let (t, p) = r.as_ref()?;
                    let c = t.chars().next().and_then(rec::half_width_kana)?;
                    Some(rec::Glyph { text: c.to_string(), fu0: (a + b) / 2.0 - 1e-3, fu1: (a + b) / 2.0 + 1e-3, prob: *p })
                })
                .collect();
            if word.len() == spans.len() {
                *line = mixed::rebuild(line, span, &[word]);
            }
        }
        Ok(())
    }

    /// The models installed: the main one and the script packs.
    fn installed(&self) -> Vec<Script> {
        Script::ALL.into_iter().filter(|s| *s == Script::Main || self.models.recognizer(*s).is_some()).collect()
    }

    /// Re-read the doubtful parts of `lines` (read by `model`) with the other installed models and
    /// keep, part by part, the reading by the model that owns its script ([`mixed`]). When there are
    /// many parts, every model reads a sample of the widest first, and only the models that won
    /// any of them read the rest.
    #[allow(clippy::too_many_arguments)]
    fn mix(
        &self,
        img: &image::Rgb,
        crops: &[rec::Crop],
        lines: &mut [rec::LineRead],
        lists: &[Vec<(f32, f32)>],
        model: Script,
        main: &Arc<rec::Recognizer>,
        eager: bool,
    ) -> Result<(), OcrError> {
        let installed = self.installed();
        let page = mixed::page_writings(lines);
        let mut parts: Vec<(usize, (f32, f32))> = Vec::new();
        let mut letters: Vec<(usize, (f32, f32))> = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            let unread = rec::unread_ink(l);
            let suspect = mixed::suspects(l, &unread, model, &installed, eager, &page);
            // The doubtful letters of lists of single letters ([`Ocr::letters`]).
            let list = lists.get(i).map_or(&[][..], Vec::as_slice);
            letters.extend(list.iter().filter(|c| suspect.iter().any(|s| s.0 < c.1 && c.0 < s.1)).map(|c| (i, *c)));
            parts.extend(suspect.into_iter().map(|span| (i, span)));
        }
        // The lines with such letters, as first read.
        let first: Vec<(usize, rec::LineRead)> =
            lines.iter().enumerate().filter(|(i, _)| letters.iter().any(|(j, _)| j == i)).map(|(i, l)| (i, l.clone())).collect();
        // Cut at the paper between words: a cut through a word reads as two halves.
        let parts = snap_parts(lines, parts, model, &installed);
        let others: Vec<Script> = installed.iter().copied().filter(|s| *s != model).collect();
        let changed = self.merge_parts(img, crops, lines, &parts, Vec::new(), &page, model, &others, main, &installed, false)?;
        // Where another model's words went into part of a line, the rest of the part is looked at
        // again word by word: a part with words in several scripts reads worse, with every model,
        // than each word on its own. (A line replaced as a whole is in one script.)
        let mut closer: Vec<(usize, (f32, f32))> = Vec::new();
        for (i, span) in changed.into_iter().filter(|(_, (a, b))| *a > 0.0 || *b < 1.0) {
            if let Some(l) = lines.get(i) {
                let unread = rec::unread_ink(l);
                closer.extend(mixed::holes(l, &unread, span).into_iter().filter(|(a, b)| (b - a) * l.ink.len() as f32 >= 8.0).map(|s| (i, s)));
            }
        }
        // The page's own model reads those parts again too: a character it skipped in a whole
        // line it may read on its own.
        self.merge_parts(img, crops, lines, &closer, Vec::new(), &page, model, &installed, main, &installed, false)?;
        // Latin words that are likely Cyrillic or Greek read as Latin look-alikes, now that the
        // other models' words show which scripts the page and each line are in: read again by the
        // models of those scripts.
        let page = mixed::page_writings(lines);
        if page.iter().any(|w| matches!(w, mixed::Writing::Cyrillic | mixed::Writing::Greek)) {
            let mut looks: Vec<Part> = Vec::new();
            let mut packs: Vec<Script> = Vec::new();
            for (i, l) in lines.iter().enumerate() {
                let (spans, scripts) = mixed::look_alike_parts(l, &page);
                if spans.is_empty() {
                    continue;
                }
                looks.extend(spans.into_iter().map(|s| (i, s)));
                for w in scripts {
                    for s in mixed::owners(w, &installed) {
                        if s != Script::Main && !packs.contains(&s) {
                            packs.push(s);
                        }
                    }
                }
            }
            let looks = snap_parts(lines, looks, model, &installed);
            if !packs.is_empty() {
                // In a line mostly in Cyrillic or Greek, the packs read without Latin letters (all
                // of them read "руб." as "py6." there); elsewhere a Latin word may be one indeed.
                let in_script = |(i, _): &Part| {
                    lines.get(*i).is_some_and(|l| matches!(mixed::major_writing(&l.glyphs), Some(mixed::Writing::Cyrillic | mixed::Writing::Greek)))
                };
                let (own, rest): (Vec<Part>, Vec<Part>) = looks.into_iter().partition(in_script);
                self.merge_parts(img, crops, lines, &own, Vec::new(), &page, model, &packs, main, &installed, true)?;
                self.merge_parts(img, crops, lines, &rest, Vec::new(), &page, model, &packs, main, &installed, false)?;
            }
        }
        self.letters(img, crops, lines, &first, &letters, model, &others, main, &installed, &page)
    }

    /// Lists of single letters ("ü ş ı ö ç", "є ї і ґ"), read letter by letter: as a whole part of
    /// a line the other models read a list as one word, losing its spaces and its odd letters, and
    /// none may read all of it well (each letter's script has its own model). Each doubtful letter
    /// (`letters`) is a part of its own, with every model's reading of the whole list cut letter by
    /// letter as candidates ([`Ocr::list_readings`]; a letter read alone loses its case), merged
    /// into the line as first read (`first`) with the rest of the line as mixed. Where that reads
    /// the list surer than the line as mixed does, it replaces it.
    #[allow(clippy::too_many_arguments)]
    fn letters(
        &self,
        img: &image::Rgb,
        crops: &[rec::Crop],
        lines: &mut [rec::LineRead],
        first: &[(usize, rec::LineRead)],
        letters: &[Part],
        model: Script,
        others: &[Script],
        main: &Arc<rec::Recognizer>,
        installed: &[Script],
        page: &[mixed::Writing],
    ) -> Result<(), OcrError> {
        if letters.is_empty() {
            return Ok(());
        }
        // Each list: its letters' extent in the line.
        let extent =
            |i: usize| -> (f32, f32) { letters.iter().filter(|(j, _)| *j == i).fold((1.0f32, 0.0f32), |(a, b), (_, (x, y))| (a.min(*x), b.max(*y))) };
        let inside = |l: &rec::LineRead, (a, b): (f32, f32)| -> Vec<rec::Glyph> {
            l.glyphs.iter().filter(|g| (a..=b).contains(&((g.fu0 + g.fu1) / 2.0))).cloned().collect()
        };
        let mut alt: Vec<rec::LineRead> = lines.to_vec();
        for (i, orig) in first {
            let span = extent(*i);
            if let Some(l) = alt.get_mut(*i) {
                let mut glyphs: Vec<rec::Glyph> =
                    l.glyphs.iter().filter(|g| !(span.0..=span.1).contains(&((g.fu0 + g.fu1) / 2.0))).cloned().collect();
                glyphs.extend(inside(orig, span));
                glyphs.sort_by(|x, y| x.fu0.total_cmp(&y.fu0));
                l.confidence = rec::confidence(&glyphs);
                l.glyphs = glyphs;
            }
        }
        let seed = self.list_readings(img, crops, &alt, letters, others, main)?;
        self.merge_parts(img, crops, &mut alt, letters, seed, page, model, others, main, installed, false)?;
        // How well a list reads: the mean probability of what was read over it, times the share
        // of its letters with something read.
        let score = |l: &rec::LineRead, i: usize| -> f32 {
            let shown: Vec<rec::Glyph> = inside(l, extent(i)).into_iter().filter(|g| !g.text.trim().is_empty()).collect();
            let mine: Vec<&Part> = letters.iter().filter(|(j, _)| *j == i).collect();
            let covered = mine.iter().filter(|(_, (a, b))| shown.iter().any(|g| (*a..=*b).contains(&((g.fu0 + g.fu1) / 2.0)))).count();
            let prob = if shown.is_empty() { 0.0 } else { shown.iter().map(|g| g.prob).sum::<f32>() / shown.len() as f32 };
            prob * covered as f32 / mine.len().max(1) as f32
        };
        for (i, _) in first {
            let (Some(l), Some(a)) = (lines.get(*i), alt.get(*i)) else { continue };
            if score(a, *i) > score(l, *i) + LIST_MARGIN {
                let new = a.clone();
                if let Some(slot) = lines.get_mut(*i) {
                    *slot = new;
                }
            }
        }
        Ok(())
    }

    /// For each letter of a list (`letters`), what every model in `others`
    /// reads there when it reads the whole list (letters next to each other) at once: a letter
    /// read on its own loses what the letters around it tell the model ("ą" read alone as "a"),
    /// so each model's reading of the list, cut letter by letter, is a candidate too
    /// ([`Ocr::merge_parts`]). Positions as fractions of each part.
    fn list_readings(
        &self,
        img: &image::Rgb,
        crops: &[rec::Crop],
        lines: &[rec::LineRead],
        letters: &[Part],
        others: &[Script],
        main: &Arc<rec::Recognizer>,
    ) -> Result<Vec<Option<Vec<mixed::Candidate>>>, OcrError> {
        let mut seed: Vec<Option<Vec<mixed::Candidate>>> = vec![Some(Vec::new()); letters.len()];
        if letters.is_empty() {
            return Ok(seed);
        }
        // The lists: letters of a line less than a line height apart.
        let mut regions: Vec<Part> = Vec::new();
        for &(i, (a, b)) in letters {
            let near = lines.get(i).map_or(0.0, |l| if l.ink.is_empty() { 0.0 } else { rec::HEIGHT as f32 / l.ink.len() as f32 });
            match regions.last_mut() {
                Some((j, r)) if *j == i && a - r.1 < near && a >= r.0 => r.1 = r.1.max(b),
                _ => regions.push((i, (a, b))),
            }
        }
        let cuts: Vec<rec::Crop> = regions.iter().filter_map(|(i, (a, b))| crops.get(*i).map(|c| c.sub(*a, *b))).collect();
        for &m in others {
            let r = if m == Script::Main { main.clone() } else { self.recognizer(m)? };
            let reads = r.read(img, &cuts).map_err(OcrError::Recognize)?;
            for (&(ri, (ra, rb)), read) in regions.iter().zip(reads) {
                for (k, &(pi, (a, b))) in letters.iter().enumerate() {
                    if pi != ri || a < ra || b > rb {
                        continue;
                    }
                    let (rk, k_len) = (rb - ra, (b - a).max(1e-6));
                    let glyphs: Vec<rec::Glyph> = read
                        .glyphs
                        .iter()
                        .map(|g| rec::Glyph {
                            text: g.text.clone(),
                            fu0: ((ra + g.fu0 * rk) - a) / k_len,
                            fu1: ((ra + g.fu1 * rk) - a) / k_len,
                            prob: g.prob,
                        })
                        .filter(|g| (0.0..=1.0).contains(&((g.fu0 + g.fu1) / 2.0)) && !g.text.trim().is_empty())
                        .collect();
                    if glyphs.is_empty() {
                        continue;
                    }
                    let read = rec::LineRead { confidence: rec::confidence(&glyphs), glyphs, ..Default::default() };
                    if let Some(Some(c)) = seed.get_mut(k) {
                        c.push(mixed::Candidate { model: m, read });
                    }
                }
            }
        }
        Ok(seed)
    }

    /// Read `parts` of `lines` with the other installed models and merge in the readings that win
    /// ([`mixed::merge_span`]). With many parts, in rounds: every model not yet chosen reads a
    /// sample of the widest parts still unsettled, and those whose words were used there read the
    /// rest; until a round chooses no new model. With `latinless`, the packs read without Latin
    /// letters ([`rec::Recognizer::read_without_latin`]). Returns the parts that changed.
    #[allow(clippy::too_many_arguments)]
    fn merge_parts(
        &self,
        img: &image::Rgb,
        crops: &[rec::Crop],
        lines: &mut [rec::LineRead],
        parts: &[Part],
        seed: Vec<Option<Vec<mixed::Candidate>>>,
        page: &[mixed::Writing],
        model: Script,
        others: &[Script],
        main: &Arc<rec::Recognizer>,
        installed: &[Script],
        latinless: bool,
    ) -> Result<Vec<Part>, OcrError> {
        if parts.is_empty() {
            return Ok(Vec::new());
        }
        let cuts: Vec<rec::Crop> = parts.iter().filter_map(|(i, (a, b))| crops.get(*i).map(|c| c.sub(*a, *b))).collect();
        // Letters of lists come with their readings in context ([`Ocr::list_readings`]) and are not
        // cut out on their own (alone, a letter loses its case and its accents' context).
        let letter: Vec<bool> = (0..cuts.len()).map(|k| seed.get(k).is_some_and(Option::is_some)).collect();
        let mut candidates: Vec<Vec<mixed::Candidate>> = seed.into_iter().map(Option::unwrap_or_default).collect();
        candidates.resize(cuts.len(), Vec::new());
        let read_with = |m: Script, which: &[usize], candidates: &mut Vec<Vec<mixed::Candidate>>| -> Result<(), OcrError> {
            let which: Vec<usize> = which.iter().copied().filter(|&k| !letter.get(k).copied().unwrap_or(false)).collect();
            if which.is_empty() {
                return Ok(());
            }
            let which = which.as_slice();
            let r = if m == Script::Main { main.clone() } else { self.recognizer(m)? };
            let sub: Vec<rec::Crop> = which.iter().filter_map(|&k| cuts.get(k).copied()).collect();
            let mut reads = r.read(img, &sub).map_err(OcrError::Recognize)?;
            if latinless && m != Script::Main {
                // Read again in the pack's own alphabet where its reading is unsure or runs letters
                // and digits together ("py6."): a sure Latin word ("macOS", "PDF") is one.
                let again = r.read_without_latin(img, &sub).map_err(OcrError::Recognize)?;
                for (read, own) in reads.iter_mut().zip(again) {
                    if read.confidence < mixed::UNSURE || rec::letters_and_digits(read) {
                        *read = own;
                    }
                }
            }
            for (&k, read) in which.iter().zip(reads) {
                if let Some(c) = candidates.get_mut(k) {
                    c.push(mixed::Candidate { model: m, read });
                }
            }
            Ok(())
        };
        let all: Vec<usize> = (0..cuts.len()).collect();
        if cuts.len() <= MIX_SAMPLE {
            for &m in others {
                read_with(m, &all, &mut candidates)?;
            }
        } else {
            // Rounds: every model not yet chosen reads a sample of the widest parts still
            // unsettled, and the models whose words were used there read every part; until a round
            // finds no new model (a page in several scripts needs several rounds: one sample of
            // four parts holds a few of its scripts at most).
            let mut order = all.clone();
            order.sort_by_key(|&k| std::cmp::Reverse(cuts.get(k).map_or(0, |c| c.width)));
            let mut sampled = vec![false; cuts.len()];
            let mut winners: Vec<Script> = Vec::new();
            for _ in 0..MIX_ROUNDS {
                let settled = |k: usize, candidates: &Vec<Vec<mixed::Candidate>>| {
                    let (Some((i, span)), Some(c)) = (parts.get(k), candidates.get(k)) else { return true };
                    lines.get(*i).is_none_or(|line| mixed::merge_span(model, line, *span, c, installed, page).is_some())
                };
                let sample: Vec<usize> = order
                    .iter()
                    .copied()
                    .filter(|&k| !sampled.get(k).copied().unwrap_or(true) && !settled(k, &candidates))
                    .take(MIX_SAMPLE)
                    .collect();
                if sample.is_empty() {
                    break;
                }
                for &k in &sample {
                    if let Some(s) = sampled.get_mut(k) {
                        *s = true;
                    }
                }
                for &m in others.iter().filter(|m| !winners.contains(m)) {
                    read_with(m, &sample, &mut candidates)?;
                }
                let mut new: Vec<Script> = Vec::new();
                for &k in &sample {
                    let (Some((i, span)), Some(c)) = (parts.get(k), candidates.get(k)) else { continue };
                    let Some(line) = lines.get(*i) else { continue };
                    if let Some((_, used)) = mixed::merge_span(model, line, *span, c, installed, page) {
                        new.extend(used.into_iter().filter(|m| !winners.contains(m) && !new.contains(m)).collect::<Vec<_>>());
                    }
                }
                if new.is_empty() {
                    break;
                }
                let rest: Vec<usize> = order.iter().copied().filter(|&k| !sampled.get(k).copied().unwrap_or(true)).collect();
                for &m in &new {
                    read_with(m, &rest, &mut candidates)?;
                }
                winners.extend(new);
            }
        }
        let mut changed = Vec::new();
        for (k, (i, span)) in parts.iter().enumerate() {
            let (Some(c), Some(line)) = (candidates.get(k), lines.get_mut(*i)) else { continue };
            if let Some((merged, _)) = mixed::merge_span(model, line, *span, c, installed, page) {
                *line = merged;
                changed.push((*i, *span));
            }
        }
        Ok(changed)
    }

    /// The script of a page, from a sample of its widest lines read with the main model and every
    /// installed script pack: the model that reads most of them (by width) surest, in a script it
    /// owns. Lines in other scripts are then read by their own models ([`Ocr::mix`]). Also
    /// whether the main model read the sample surely (then only the packs of Latin look-alike
    /// scripts are asked, and the main model won).
    fn detect_script(&self, img: &image::Rgb, crops: &[rec::Crop], main: &Arc<rec::Recognizer>) -> Result<(Script, bool), OcrError> {
        let mut order: Vec<usize> = (0..crops.len()).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(crops.get(i).map_or(0, |c| c.width)));
        let sample: Vec<rec::Crop> = order
            .iter()
            .take(AUTO_SAMPLE)
            .filter_map(|&i| crops.get(i).copied())
            .map(|c| if c.along_text() { c.middle(AUTO_HEIGHTS) } else { c })
            .collect();
        // Votes count each line by its full width.
        let widths: Vec<usize> = order.iter().take(AUTO_SAMPLE).filter_map(|&i| crops.get(i).map(|c| c.width)).collect();
        if sample.is_empty() {
            return Ok((Script::Main, false));
        }
        let installed = self.installed();
        let first = main.read(img, &sample).map_err(OcrError::Recognize)?;
        // Read surely by the main model in a script it owns (Latin, CJK) across most of the
        // sample, the page can only be in a script whose letters pass for Latin ones (Cyrillic,
        // Greek): the other packs would read it worse, and aren't asked.
        let sure: usize = first
            .iter()
            .zip(&widths)
            .filter(|(l, _)| {
                l.confidence >= AUTO_SURE
                    && mixed::writing_of(l.glyphs.iter().map(|g| g.text.as_str()))
                        .is_some_and(|w| mixed::owners(w, &installed).contains(&Script::Main))
            })
            .map(|(_, w)| *w)
            .sum();
        let look_alikes = sure * 5 >= widths.iter().sum::<usize>() * 4;
        let mut readings: Vec<(Script, Vec<rec::LineRead>)> = vec![(Script::Main, first)];
        // Each line votes (by its width) for the model that reads it surest in a script it owns;
        // the main model wins near ties.
        let tally = |readings: &[(Script, Vec<rec::LineRead>)], lines: usize| -> Vec<(Script, usize)> {
            let mut votes: Vec<(Script, usize)> = readings.iter().map(|(s, _)| (*s, 0)).collect();
            for (j, crop) in sample.iter().enumerate().take(lines) {
                let mut best: Option<(Script, f32)> = None;
                for (s, lines) in readings {
                    let Some(l) = lines.get(j) else { continue };
                    let text: Vec<&str> = l.glyphs.iter().map(|g| g.text.as_str()).collect();
                    let own = mixed::writing_of(text.iter().copied()).is_some_and(|w| mixed::owners(w, &installed).contains(s));
                    if !own || l.confidence < 0.5 {
                        continue;
                    }
                    let margin = if best.is_some_and(|b| b.0 == Script::Main) { 0.02 } else { 0.0 };
                    if best.is_none_or(|b| l.confidence > b.1 + margin) {
                        best = Some((*s, l.confidence));
                    }
                }
                if let Some((s, _)) = best
                    && let Some(v) = votes.iter_mut().find(|v| v.0 == s)
                {
                    v.1 += widths.get(j).copied().unwrap_or(crop.width);
                }
            }
            votes
        };
        let votes = if look_alikes {
            // A page the main model reads surely: the Russian and Greek packs read the widest few
            // sample lines, and the other Cyrillic pack only when the Russian one wins one.
            let few: Vec<rec::Crop> = sample.iter().take(LOOK_ALIKE_SAMPLE).copied().collect();
            for s in [Script::EastSlavic, Script::Greek].into_iter().filter(|s| installed.contains(s)) {
                readings.push((s, self.recognizer(s)?.read(img, &few).map_err(OcrError::Recognize)?));
            }
            let votes = tally(&readings, few.len());
            if installed.contains(&Script::Cyrillic) && votes.iter().any(|v| v.0 == Script::EastSlavic && v.1 > 0) {
                readings.push((Script::Cyrillic, self.recognizer(Script::Cyrillic)?.read(img, &few).map_err(OcrError::Recognize)?));
                tally(&readings, few.len())
            } else {
                votes
            }
        } else {
            for s in AUTO_ORDER.into_iter().filter(|s| installed.contains(s)) {
                readings.push((s, self.recognizer(s)?.read(img, &sample).map_err(OcrError::Recognize)?));
            }
            tally(&readings, sample.len())
        };
        // The first with the most votes: the main model on a tie.
        let script = votes.iter().fold((Script::Main, 0usize), |best, &(s, v)| if v > best.1 { (s, v) } else { best }).0;
        Ok((script, look_alikes && script == Script::Main))
    }
}

/// The em of a line's font in pixels of its cut: for each word of three letters or more, the width
/// of its ink (out to the paper either side) over its width in Helvetica; the median, and how many
/// words it is of.
fn line_em(line: &rec::LineRead) -> Option<(f32, usize)> {
    let mut ems: Vec<f32> = Vec::new();
    let w = line.ink.len() as f32;
    for (a, b) in rec::word_ranges(&line.glyphs) {
        let glyphs = line.glyphs.get(a..b).unwrap_or(&[]);
        let text: String = glyphs.iter().map(|g| g.text.as_str()).collect();
        let (Some(first), Some(last)) = (glyphs.first(), glyphs.last()) else { continue };
        if text.chars().filter(|c| c.is_alphanumeric()).count() < 3 {
            continue;
        }
        let (x0, x1) = rec::snap_to_gaps(line, (first.fu0, last.fu1));
        let ink: Vec<usize> = ((x0 * w) as usize..(x1 * w) as usize).filter(|&x| line.ink.get(x).is_some_and(|d| *d >= 0.5)).collect();
        let (Some(&i0), Some(&i1)) = (ink.first(), ink.last()) else { continue };
        // (The ink lacks the side bearings of the first and last letters, about a twentieth of an
        // em each.)
        let units = helvetica_width(&text, 1.0) as f32 - 2.0 * SIDE_BEARING;
        if units > 0.0 {
            ems.push((i1 - i0 + 1) as f32 / units);
        }
    }
    ems.sort_by(f32::total_cmp);
    ems.get(ems.len() / 2).copied().filter(|e| e.is_finite() && *e > 0.0).map(|e| (e, ems.len()))
}

/// `parts` of `lines` widened to the gaps between words ([`rec::snap_to_gaps`]), but never over a
/// word the page's model read surely in a script it owns ([`mixed::sure_words`]: another model
/// would read it worse); parts of one line that then overlap are joined.
fn snap_parts(lines: &[rec::LineRead], parts: Vec<Part>, model: Script, installed: &[Script]) -> Vec<Part> {
    let mut out: Vec<Part> = Vec::with_capacity(parts.len());
    for (i, span) in parts {
        let span = match lines.get(i) {
            Some(l) => {
                let (a, b) = rec::snap_to_gaps(l, span);
                // Never over a word the page's model read surely in a script it owns (or digits),
                // but digits run into the part (less paper between than between words) may be a
                // piece of its word ("3" for the left of "औ" in "और").
                let gap = rec::WORD_GAP_MIN * rec::HEIGHT as f32;
                let digits = |g: &(f32, f32)| {
                    let text: String = l.glyphs.iter().filter(|x| (g.0..=g.1).contains(&((x.fu0 + x.fu1) / 2.0))).map(|x| x.text.as_str()).collect();
                    !text.is_empty() && text.chars().all(|c| c.is_ascii_digit())
                };
                let glued = |g: &(f32, f32)| {
                    let (a, b) = if g.1 <= span.0 { (g.1, span.0) } else { (span.1, g.0) };
                    digits(g) && (rec::paper_run(l, a, b) as f32) < gap
                };
                let solid: Vec<((f32, f32), (f32, f32))> = mixed::sure_words(l, model, installed).into_iter().filter(|(g, _)| !glued(g)).collect();
                let lo = solid.iter().filter(|(g, _)| g.1 <= span.0).map(|(_, r)| r.1.min(span.0)).fold(a, f32::max);
                let hi = solid.iter().filter(|(g, _)| g.0 >= span.1).map(|(_, r)| r.0.max(span.1)).fold(b, f32::min);
                (lo.min(span.0), hi.max(span.1))
            }
            None => span,
        };
        match out.last_mut() {
            Some((j, last)) if *j == i && span.0 <= last.1 => last.1 = last.1.max(span.1),
            _ => out.push((i, span)),
        }
    }
    out
}

/// Lines looked at to tell which way up a page is…
const ORIENT_SAMPLE: usize = 4;
/// …found on a copy at most this many pixels on its longer side (640 px is ~6.25× fewer pixels
/// than 1600 px; recognition still crops from the full-resolution image so upright checks stay exact).
const ORIENT_SIDE: f32 = 640.0;
/// How sure some model's reading of a page the usual way up must be for it to be taken as the
/// right way up without reading it turned.
const ORIENT_SURE: f32 = 0.9;
/// How much surer the reading of a turned page must be than the upright one's.
const ORIENT_MARGIN: f32 = 0.1;

/// How many quarter turns clockwise `img` needs to read upright: its lines are found at reduced
/// size ([`ORIENT_SIDE`]); when most are taller than wide the page is turned a quarter turn one way or the other,
/// else it is upright or upside down; the longest few lines are read both ways and the surer
/// reading wins (upright, or top to bottom as vertical writing reads, unless the other is surer
/// by [`ORIENT_MARGIN`]).
fn orientation(
    img: &image::Rgb,
    detector: &det::Detector,
    reader: &rec::Recognizer,
    others: impl FnOnce() -> Result<Vec<Arc<rec::Recognizer>>, OcrError>,
) -> Result<u8, OcrError> {
    let side = img.width().max(img.height()).max(1) as f32;
    let boxes = detector.detect(img, (ORIENT_SIDE / side).min(1.0)).map_err(OcrError::Recognize)?;
    let tall = |b: &rten_imageproc::RotatedRect| b.height() >= 1.5 * b.width();
    let n_tall = boxes.iter().filter(|b| tall(b)).count();
    if boxes.is_empty() {
        return Ok(0);
    }
    let sideways = 2 * n_tall > boxes.len();
    let (usual, other) = if sideways { (3u8, 1u8) } else { (0, 2) };
    let mut sample: Vec<&rten_imageproc::RotatedRect> = boxes.iter().filter(|b| tall(b) == sideways).collect();
    sample.sort_by(|a, b| b.width().max(b.height()).total_cmp(&a.width().max(a.height())));
    sample.truncate(ORIENT_SAMPLE);
    let score = |reader: &rec::Recognizer, k: u8| -> Result<f32, OcrError> {
        // The middle of each line, at most a dozen line heights of it, is enough to tell.
        let crops: Vec<rec::Crop> = sample.iter().map(|b| rec::Crop::turned(b, k)).filter(|c| c.along_text()).map(|c| c.middle(12.0)).collect();
        let reads = reader.read(img, &crops).map_err(OcrError::Recognize)?;
        let glyphs: Vec<&rec::Glyph> = reads.iter().flat_map(|l| &l.glyphs).filter(|g| !g.text.trim().is_empty()).collect();
        Ok(if glyphs.is_empty() { 0.0 } else { glyphs.iter().map(|g| g.prob).sum::<f32>() / glyphs.len() as f32 })
    };
    let first = score(reader, usual)?;
    // An upright page read surely needs no second reading.
    if !sideways && first >= 0.85 {
        return Ok(0);
    }
    // Otherwise each way up is read by every model at hand (with the language detected, the
    // page may be in any script), and the surest reading counts; the usual way first, and when
    // some model reads it surely (a page in another script, read the right way up) that is how
    // the page reads, with no model reading it turned.
    let others = others()?;
    let mut up = first;
    for r in &others {
        up = up.max(score(r, usual)?);
    }
    if !sideways && up >= ORIENT_SURE {
        return Ok(usual);
    }
    let mut turned = score(reader, other)?;
    for r in &others {
        turned = turned.max(score(r, other)?);
    }
    Ok(if turned > up + ORIENT_MARGIN { other } else { usual })
}

/// A box `[left, top, right, bottom]` of an image turned `quarter_turns` clockwise (`w` × `h`
/// pixels, turned) as the box of the image as given.
fn unturn(r: [f32; 4], quarter_turns: u8, w: f32, h: f32) -> [f32; 4] {
    let back = |x: f32, y: f32| match quarter_turns % 4 {
        // Turned clockwise: the given image's (x, y) is at (H - y, x), H its height (= w here).
        1 => (y, w - x),
        2 => (w - x, h - y),
        3 => (h - y, x),
        _ => (x, y),
    };
    let (a, b) = (back(r[0], r[1]), back(r[2], r[3]));
    [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)]
}

/// The page cleaned up as `p` says: a grey copy (or `None` when no step applies or the page is
/// too large to copy), the turn applied to straighten it, and its skew in degrees.
fn cleaned(img: &image::Rgb, p: &Preprocess) -> (Option<image::Rgb>, Option<prep::Rotation>, f32) {
    if *p == Preprocess::NONE {
        return (None, None, 0.0);
    }
    let Some(mut g) = prep::Grey::from_rgb(img) else { return (None, None, 0.0) };
    if p.flatten {
        prep::flatten(&mut g);
    }
    // Speckles first: they would pass for the page's darkest ink.
    if p.despeckle && prep::noise_level(&g) > prep::SPECKLED {
        prep::despeckle(&mut g);
    }
    if p.remove_bleed {
        prep::remove_faint(&mut g);
    }
    let mut rotation = None;
    let mut skew = 0.0;
    if p.deskew {
        skew = prep::skew_angle(&g);
        if skew != 0.0
            && let Some((turned, rot)) = prep::rotate(&g, skew)
        {
            g = turned;
            rotation = Some(rot);
        }
    }
    let (w, h) = (g.w, g.h);
    (image::Rgb::grey(g.px, w, h), rotation, skew)
}

/// A word placed on a page, in PDF user space: the bottom-left corner of its box, and the
/// vectors along its bottom edge (`across`, left → right as read) and its left edge (`up`); and
/// how sure recognition was of it (0 to 1), kept in the text layer ([`text_layer`]).
#[derive(Clone, Debug, PartialEq)]
pub struct PlacedWord {
    pub text: String,
    pub origin: [f64; 2],
    pub across: [f64; 2],
    pub up: [f64; 2],
    pub confidence: f32,
}

impl PlacedWord {
    /// Place a word of a page read turned ([`Page::orientation`] quarter turns clockwise): its
    /// box is in the image as given, its text runs as the turned page reads.
    pub fn place_turned(word: &Word, to_user: impl Fn(f32, f32) -> [f64; 2], quarter_turns: u8) -> PlacedWord {
        let [l, t, r, b] = word.rect;
        // The upright box's bottom-left, bottom-right and top-left corners in the given image.
        let (o, br, tl) = match quarter_turns % 4 {
            1 => ((r, b), (r, t), (l, b)),
            2 => ((r, t), (l, t), (r, b)),
            3 => ((l, t), (l, b), (r, t)),
            _ => ((l, b), (r, b), (l, t)),
        };
        let (o, br, tl) = (to_user(o.0, o.1), to_user(br.0, br.1), to_user(tl.0, tl.1));
        PlacedWord {
            text: word.text.clone(),
            origin: o,
            across: [br[0] - o[0], br[1] - o[1]],
            up: [tl[0] - o[0], tl[1] - o[1]],
            confidence: word.confidence,
        }
    }

    /// Place a pixel-space word with `to_user`, which maps an image pixel (x right, y down) to
    /// user space.
    pub fn place(word: &Word, to_user: impl Fn(f32, f32) -> [f64; 2]) -> PlacedWord {
        let [l, t, r, b] = word.rect;
        let o = to_user(l, b);
        let br = to_user(r, b);
        let tl = to_user(l, t);
        PlacedWord {
            text: word.text.clone(),
            origin: o,
            across: [br[0] - o[0], br[1] - o[1]],
            up: [tl[0] - o[0], tl[1] - o[1]],
            confidence: word.confidence,
        }
    }
}

/// Helvetica's ascender and descender (em fractions): a word box spans about this much. The
/// invisible fonts use the same proportions, so highlights look the same in either.
const BOX_EM: f64 = 0.93;
const DESCENT: f64 = 0.21;

/// The key of the property list around each word of the text layer that holds how sure
/// recognition was of it (`/Span << /PCConf 0.62 >> BDC … EMC`): a second-class name, which
/// readers that don't know it ignore (ISO 32000-2 §14.6.2).
pub const CONFIDENCE_KEY: &str = "PCConf";

/// Glyphs in one invisible font (one-byte codes, 0 unused).
const GLYPHS_PER_FONT: usize = 255;

fn num(v: f64) -> String {
    let s = format!("{:.4}", if v.abs() < 1e-9 { 0.0 } else { v });
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

/// A font that draws nothing, for recognised text Helvetica can't encode: code `k` (1-based)
/// stands for `glyphs[k - 1]` (its ToUnicode meaning), every glyph one em wide. Written by
/// `pdfcraft_edit::stamp_invisible_text` as a Type 3 font with empty glyph procedures.
#[derive(Clone, Debug, PartialEq)]
pub struct InvisibleFont {
    pub name: String,
    pub glyphs: Vec<String>,
}

/// The invisible text over a page: its content and the fonts it names besides `/PCHelv`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct TextLayer {
    pub content: Vec<u8>,
    pub fonts: Vec<InvisibleFont>,
}

/// A font name that is the same exactly when the glyph list is (FNV-1a over it), so a layer
/// added again to the same page never repoints an older layer's codes.
fn font_name(glyphs: &[String]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for g in glyphs {
        for b in g.bytes().chain([0u8]) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("PCOcr{h:016x}")
}

/// Whether `c` belongs to a right-to-left script (Hebrew, Arabic and their presentation forms).
pub(crate) fn is_rtl(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF)
}

fn sub(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

fn add(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] + b[0], a[1] + b[1]]
}

/// The space between word `a` and the word after it, `b`, when they are on the same line: where
/// it starts on the baseline and how wide it is. `b` may follow `a` to the right, or to the left
/// in a right-to-left line.
fn gap_between(a: &PlacedWord, b: &PlacedWord) -> Option<([f64; 2], f64)> {
    let (la, lb) = (a.across[0].hypot(a.across[1]), b.across[0].hypot(b.across[1]));
    let (ha, hb) = (a.up[0].hypot(a.up[1]), b.up[0].hypot(b.up[1]));
    if la <= 0.0 || lb <= 0.0 || ha <= 0.0 || !(0.5..=2.0).contains(&(hb / ha)) {
        return None;
    }
    let u = [a.across[0] / la, a.across[1] / la];
    if (b.across[0] * u[0] + b.across[1] * u[1]) / lb < 0.95 {
        return None;
    }
    let em = ha / BOX_EM;
    let along = |d: [f64; 2]| d[0] * u[0] + d[1] * u[1];
    let across = |d: [f64; 2]| d[1] * u[0] - d[0] * u[1];
    let near = |d: [f64; 2]| (-0.3 * em..=2.0 * em).contains(&along(d)) && across(d).abs() <= 0.5 * em;
    let (a_end, b_end) = (add(a.origin, a.across), add(b.origin, b.across));
    let (start, d) = if near(sub(b.origin, a_end)) {
        (a_end, sub(b.origin, a_end))
    } else if near(sub(a.origin, b_end)) {
        (b_end, sub(a.origin, b_end))
    } else {
        return None;
    };
    Some((start, along(d).max(0.05 * em)))
}

/// Page content that writes `words` (in reading order) as invisible text, each word stretched
/// to its box so selection and search highlight the right place. Words standard Helvetica
/// (WinAnsiEncoding) can encode use `/PCHelv`; others use invisible fonts that can stand for any
/// character. Those carry an explicit space to the next word on their line (text extraction
/// doesn't guess spaces between Korean, Indic or Arabic words), and right-to-left words are
/// written in visual order, as PDF writers store shaped right-to-left text. Marked content `/OCR`
/// so it can be told apart from the page's own text; each word in marked content
/// `/Span << /PCConf c >>` holding its confidence ([`CONFIDENCE_KEY`]), so a reopened document
/// still knows which words are doubtful (other readers ignore the property).
pub fn text_layer(words: &[PlacedWord]) -> TextLayer {
    let invisible: Vec<bool> = words.iter().map(|w| pdfcraft_fonts::first_non_win_ansi(&w.text).is_some()).collect();
    let spaces: Vec<Option<([f64; 2], f64)>> = (0..words.len())
        .map(|i| {
            let (a, b) = (words.get(i)?, words.get(i + 1)?);
            let either = invisible.get(i).copied().unwrap_or(false) || invisible.get(i + 1).copied().unwrap_or(false);
            if either { gap_between(a, b) } else { None }
        })
        .collect();
    // Every character of the words Helvetica can't encode gets a code in an invisible font, in
    // order of first use (the space too, when one is written).
    let mut chars: Vec<char> = Vec::new();
    let mut index: HashMap<char, usize> = HashMap::new();
    let used = words.iter().zip(&invisible).filter(|(_, inv)| **inv).flat_map(|(w, _)| w.text.chars());
    for c in used.chain(spaces.iter().any(Option::is_some).then_some(' ')) {
        index.entry(c).or_insert_with(|| {
            chars.push(c);
            chars.len() - 1
        });
    }
    let fonts: Vec<InvisibleFont> = chars
        .chunks(GLYPHS_PER_FONT)
        .map(|chunk| {
            let glyphs: Vec<String> = chunk.iter().map(|c| c.to_string()).collect();
            InvisibleFont { name: font_name(&glyphs), glyphs }
        })
        .collect();

    let mut out = b"/OCR BMC\nBT\n3 Tr\n".to_vec();
    let mut current: Option<String> = None;
    let mut select = |out: &mut Vec<u8>, name: &str| {
        if current.as_deref() != Some(name) {
            out.extend_from_slice(format!("/{name} 1 Tf\n").as_bytes());
            current = Some(name.to_string());
        }
    };
    // Characters in invisible fonts, one hex string per run in the same font; the text position
    // carries on across a font change.
    let show = |out: &mut Vec<u8>, text: &str, select: &mut dyn FnMut(&mut Vec<u8>, &str)| {
        let mut run: Option<(usize, String)> = None;
        let mut flush = |out: &mut Vec<u8>, run: &mut Option<(usize, String)>| {
            if let Some((f, hex)) = run.take()
                && let Some(font) = fonts.get(f)
            {
                select(out, &font.name);
                out.extend_from_slice(format!("<{hex}> Tj\n").as_bytes());
            }
        };
        for c in text.chars() {
            let Some(&i) = index.get(&c) else { continue };
            let (f, code) = (i / GLYPHS_PER_FONT, i % GLYPHS_PER_FONT + 1);
            if run.as_ref().is_some_and(|(rf, _)| *rf != f) {
                flush(out, &mut run);
            }
            run.get_or_insert_with(|| (f, String::new())).1.push_str(&format!("{code:02X}"));
        }
        flush(out, &mut run);
    };
    let matrix = |across: [f64; 2], width: f64, up: [f64; 2], origin: [f64; 2]| {
        // The em square: its height spans the box; its width is stretched to fit the text.
        let em = [up[0] / BOX_EM, up[1] / BOX_EM];
        let o = [origin[0] + em[0] * DESCENT, origin[1] + em[1] * DESCENT];
        let m = [across[0] / width, across[1] / width, em[0], em[1], o[0], o[1]];
        m.iter().map(|v| num(*v)).collect::<Vec<_>>().join(" ")
    };
    for (i, w) in words.iter().enumerate() {
        let inv = invisible.get(i).copied().unwrap_or(false);
        let width = if inv { w.text.chars().count() as f64 } else { helvetica_width(&w.text, 1.0) };
        let height = w.up[0].hypot(w.up[1]);
        if width <= 0.0 || height <= 0.0 {
            continue;
        }
        let m = matrix(w.across, width, w.up, w.origin);
        let confidence = if w.confidence.is_finite() { w.confidence.clamp(0.0, 1.0) } else { 0.0 };
        out.extend_from_slice(format!("/Span <</{CONFIDENCE_KEY} {}>> BDC\n", num(f64::from((confidence * 100.0).round() / 100.0))).as_bytes());
        if inv {
            out.extend_from_slice(format!("{m} Tm\n").as_bytes());
            let text = if w.text.chars().any(is_rtl) { rec::visual_to_logical(&w.text) } else { w.text.clone() };
            show(&mut out, &text, &mut select);
        } else {
            select(&mut out, "PCHelv");
            out.extend_from_slice(format!("{m} Tm ").as_bytes());
            out.extend(pdfcraft_fonts::literal(&pdfcraft_fonts::win_ansi(&w.text)));
            out.extend_from_slice(b" Tj\n");
        }
        out.extend_from_slice(b"EMC\n");
        if let Some(Some((start, gap))) = spaces.get(i) {
            let len = w.across[0].hypot(w.across[1]).max(1e-9);
            let u = [w.across[0] / len * gap, w.across[1] / len * gap];
            out.extend_from_slice(format!("{} Tm\n", matrix(u, 1.0, w.up, *start)).as_bytes());
            show(&mut out, " ", &mut select);
        }
    }
    out.extend_from_slice(b"ET\nEMC\n");
    TextLayer { content: out, fonts }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_words_through_the_mapping() {
        // 2 pixels per point, page 612 × 792, y flipped.
        let to_user = |x: f32, y: f32| [x as f64 / 2.0, 792.0 - y as f64 / 2.0];
        let w = PlacedWord::place(&Word { text: "Hello".into(), rect: [100.0, 200.0, 300.0, 240.0], confidence: 1.0 }, to_user);
        assert_eq!(w.origin, [50.0, 672.0]);
        assert_eq!(w.across, [100.0, 0.0]);
        assert_eq!(w.up, [0.0, 20.0]);
    }

    /// Upstream's guard (#1112) that every character the model can recognise fits the text layer:
    /// characters Helvetica's WinAnsiEncoding can't hold go into invisible Type 3 fonts with
    /// ToUnicode meanings, so none is ever saved as `?`.
    #[test]
    fn the_model_alphabet_fits_the_text_layer_font() {
        let at = |text: &str| PlacedWord { text: text.into(), origin: [0.0, 0.0], across: [30.0, 0.0], up: [0.0, 9.3], confidence: 1.0 };
        let words: Vec<PlacedWord> =
            ["Ünïcödé", "Ελληνικά", "Кириллица", "中文", "日本語", "한국어", "العربية", "हिन्दी", "ไทย"].iter().map(|t| at(t)).collect();
        let layer = text_layer(&words);
        let held: String = layer.fonts.iter().flat_map(|f| f.glyphs.iter().cloned()).collect();
        for w in &words {
            for c in w.text.chars().filter(|c| pdfcraft_fonts::first_undrawable(&c.to_string()).is_some()) {
                assert!(held.contains(c), "{c:?} of {:?} has no glyph in the text layer", w.text);
            }
        }
        assert!(!String::from_utf8_lossy(&layer.content).contains('?'), "nothing is written as ?");
    }

    fn at_hi() -> PlacedWord {
        PlacedWord { text: "Hi".into(), origin: [10.0, 20.0], across: [30.0, 0.0], up: [0.0, 9.3], confidence: 0.618 }
    }

    #[test]
    fn text_layer_is_invisible_text_fitted_to_each_box() {
        let w = at_hi();
        let layer = text_layer(&[w]);
        let s = String::from_utf8(layer.content).unwrap();
        assert!(s.contains("3 Tr") && s.contains("/PCHelv 1 Tf"), "{s}");
        let width = helvetica_width("Hi", 1.0);
        assert!(s.contains(&format!("{} 0 0 10 10 22.1 Tm (Hi) Tj", num(30.0 / width))), "{s}");
        assert!(s.starts_with("/OCR BMC") && s.ends_with("EMC\n"));
        assert!(layer.fonts.is_empty(), "Latin text needs only Helvetica");
        // The word's confidence, rounded, in a property list around it.
        assert!(s.contains("/Span <</PCConf 0.62>> BDC\n/PCHelv 1 Tf\n"), "{s}");
        assert!(s.contains("(Hi) Tj\nEMC\nET\nEMC\n"), "{s}");
        // Out-of-range and non-finite confidences are written in range.
        for (c, want) in [(f32::NAN, "0"), (-3.0, "0"), (7.0, "1")] {
            let layer = text_layer(&[PlacedWord { confidence: c, ..at_hi() }]);
            assert!(String::from_utf8(layer.content).unwrap().contains(&format!("/PCConf {want}>>")), "{c}");
        }
    }

    #[test]
    fn text_helvetica_cannot_encode_uses_invisible_fonts_one_em_per_character() {
        let at = |text: &str| PlacedWord { text: text.into(), origin: [0.0, 0.0], across: [30.0, 0.0], up: [0.0, 9.3], confidence: 1.0 };
        let layer = text_layer(&[at("Café"), at("Łódź"), at("日本語")]);
        // Helvetica text is WinAnsi bytes, not UTF-8.
        let s = String::from_utf8_lossy(&layer.content).into_owned();
        assert_eq!(layer.fonts.len(), 1);
        let f = &layer.fonts[0];
        assert_eq!(f.glyphs.concat(), "Łódź日本語");
        // Café is WinAnsi; Łódź is four codes in one run, stretched over its box: 30 / 4 per em.
        assert!(s.contains("/PCHelv 1 Tf\n") && s.contains("(Caf"), "{s}");
        assert!(s.contains(&format!("/{} 1 Tf\n<01020304> Tj", f.name)), "{s}");
        assert!(s.contains("7.5 0 0 10 0 2.1 Tm"), "{s}");
        assert!(s.contains("<050607> Tj"), "{s}");
        // Back to Helvetica only when needed: one switch each way.
        assert_eq!(s.matches(" 1 Tf").count(), 2, "{s}");
    }

    #[test]
    fn invisible_words_on_one_line_get_a_space_between_them_and_rtl_is_stored_visually() {
        let at = |text: &str, x: f64, y: f64| PlacedWord { text: text.into(), origin: [x, y], across: [30.0, 0.0], up: [0.0, 9.3], confidence: 1.0 };
        // Two Korean words 5 apart on a line, then one on the next line.
        let layer = text_layer(&[at("한국", 0.0, 100.0), at("어", 35.0, 100.0), at("다음", 0.0, 80.0)]);
        let s = String::from_utf8(layer.content.clone()).unwrap();
        assert_eq!(layer.fonts[0].glyphs.concat(), "한국어다음 ");
        // The space spans the gap (5 wide) from the end of the first word, and only there.
        assert!(s.contains("5 0 0 10 30 102.1 Tm\n<06> Tj"), "{s}");
        assert_eq!(s.matches("<06> Tj").count(), 1, "{s}");
        // A right-to-left word: stored in visual order (as read on the page, left to right).
        let layer = text_layer(&[at("فاتورة", 0.0, 0.0)]);
        let s = String::from_utf8(layer.content).unwrap();
        assert_eq!(layer.fonts[0].glyphs.concat(), "فاتورة");
        assert!(s.contains("<060504030201> Tj"), "{s}");
        // Right-to-left reading order: the next word lies to the left.
        let rtl = [at("ب", 40.0, 0.0), at("ا", 0.0, 0.0)];
        assert_eq!(gap_between(&rtl[0], &rtl[1]).map(|(o, g)| (o, (g * 1e6).round() / 1e6)), Some(([30.0, 0.0], 10.0)));
        // Latin neighbours keep relying on text extraction's own gap detection.
        let layer = text_layer(&[at("Hello", 0.0, 0.0), at("World", 35.0, 0.0)]);
        assert!(layer.fonts.is_empty());
    }

    #[test]
    fn many_different_characters_spread_over_several_fonts() {
        let text: String = (0..600u32).filter_map(|i| char::from_u32(0x4E00 + i)).collect();
        let w = PlacedWord { text, origin: [0.0, 0.0], across: [600.0, 0.0], up: [0.0, 9.3], confidence: 1.0 };
        let layer = text_layer(&[w]);
        assert_eq!(layer.fonts.iter().map(|f| f.glyphs.len()).collect::<Vec<_>>(), [255, 255, 90]);
        let s = String::from_utf8(layer.content).unwrap();
        for f in &layer.fonts {
            assert!(s.contains(&format!("/{} 1 Tf", f.name)));
        }
        // Distinct glyph lists, distinct names.
        assert_ne!(layer.fonts[0].name, layer.fonts[1].name);
        assert_eq!(font_name(&layer.fonts[0].glyphs), layer.fonts[0].name);
    }

    #[test]
    fn words_of_a_turned_page_are_placed_as_it_reads() {
        // The image as given, y down; user space = pixels, y up from 1000.
        let to_user = |x: f32, y: f32| [x as f64, 1000.0 - y as f64];
        let word = Word { text: "Up".into(), rect: [100.0, 200.0, 120.0, 300.0], confidence: 1.0 };
        // A page turned a quarter turn anticlockwise reads bottom to top, letters' tops to the left.
        let w = PlacedWord::place_turned(&word, to_user, 1);
        assert_eq!((w.origin, w.across, w.up), ([120.0, 700.0], [0.0, 100.0], [-20.0, 0.0]));
        // Turned the other way: top to bottom, tops to the right.
        let w = PlacedWord::place_turned(&word, to_user, 3);
        assert_eq!((w.origin, w.across, w.up), ([100.0, 800.0], [0.0, -100.0], [20.0, 0.0]));
        // Upside down: right to left.
        let w = PlacedWord::place_turned(&word, to_user, 2);
        assert_eq!((w.origin, w.across), ([120.0, 800.0], [-20.0, 0.0]));
        assert_eq!(PlacedWord::place_turned(&word, to_user, 0), PlacedWord::place(&word, to_user));
        // Boxes of a turned image map back onto the image as given (here 400 × 300, turned).
        assert_eq!(unturn([10.0, 20.0, 30.0, 60.0], 1, 400.0, 300.0), [20.0, 370.0, 60.0, 390.0]);
        assert_eq!(unturn([10.0, 20.0, 30.0, 60.0], 2, 400.0, 300.0), [370.0, 240.0, 390.0, 280.0]);
        assert_eq!(unturn([10.0, 20.0, 30.0, 60.0], 3, 400.0, 300.0), [240.0, 10.0, 280.0, 30.0]);
    }

    #[test]
    fn rotated_pages_keep_the_reading_direction() {
        // A page turned 90°: image x runs up the page.
        let to_user = |x: f32, y: f32| [y as f64, x as f64];
        let w = PlacedWord::place(&Word { text: "Up".into(), rect: [0.0, 0.0, 50.0, 10.0], confidence: 1.0 }, to_user);
        assert_eq!(w.across, [0.0, 50.0]);
        assert_eq!(w.up, [-10.0, 0.0]);
    }

    #[test]
    fn every_language_has_a_model_and_a_unique_code() {
        for (code, name) in LANGUAGES {
            assert!(script(code).is_some(), "{code} {name}");
        }
        let mut codes: Vec<&str> = LANGUAGES.iter().map(|l| l.0).collect();
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), LANGUAGES.len());
        assert_eq!(LANGUAGES[0].0, "en", "the default comes first");
        assert_eq!(LANGUAGES[1].0, AUTO, "then automatic detection");
        assert!(LANGUAGES[2..].windows(2).all(|w| w[0].1 < w[1].1), "then alphabetical by name");
        assert_eq!(script(AUTO), Some(Script::Main));
        for s in Script::ALL {
            assert_eq!(script(language_for(s)), Some(s), "{s:?}");
        }
        assert_eq!(language_for(Script::Main), "en");
        assert_eq!(language_for(Script::Arabic), "ar");
        // Automatic detection tries every pack.
        for s in Script::ALL.into_iter().filter(|s| *s != Script::Main) {
            assert!(AUTO_ORDER.contains(&s), "{s:?}");
        }
        assert_eq!(script("en"), Some(Script::Main));
        assert_eq!(script("ja"), Some(Script::Main));
        assert_eq!(script("uk"), Some(Script::EastSlavic));
        assert_eq!(script("fa"), Some(Script::Arabic));
        assert_eq!(script("xx"), None);
        assert_eq!(language_name("de"), "German");
        // Every pack is reachable from some language.
        for s in Script::ALL {
            assert!(LANGUAGES.iter().any(|(c, _)| script(c) == Some(s)), "{s:?}");
        }
    }

    fn line(words: &[(&str, [f32; 4])]) -> Line {
        Line { words: words.iter().map(|(t, r)| Word { text: (*t).into(), rect: *r, confidence: 1.0 }).collect() }
    }

    #[test]
    fn lines_side_by_side_read_in_the_script_direction() {
        let a = line(&[("left", [0.0, 100.0, 50.0, 120.0])]);
        let b = line(&[("right", [100.0, 102.0, 150.0, 121.0])]);
        let c = line(&[("below", [0.0, 140.0, 150.0, 160.0])]);
        let text = |ls: Vec<Line>| ls.iter().map(Line::text).collect::<Vec<_>>();
        assert_eq!(text(reading_order(vec![c.clone(), b.clone(), a.clone()], false)), ["left", "right", "below"]);
        assert_eq!(text(reading_order(vec![c, b, a], true)), ["right", "left", "below"]);
    }

    #[test]
    fn a_crooked_scan_reads_line_by_line() {
        // Lines sloping down to the right by 0.1; the second is one right-aligned word.
        let words = |y0: f32, x0: f32, n: usize| -> Line {
            Line {
                words: (0..n)
                    .map(|i| {
                        let x = x0 + i as f32 * 300.0;
                        let y = y0 + x * 0.1;
                        Word { text: format!("w{y0}-{i}"), rect: [x, y, x + 250.0, y + 30.0], confidence: 1.0 }
                    })
                    .collect(),
            }
        };
        let lines = vec![words(100.0, 0.0, 3), words(160.0, 600.0, 1), words(220.0, 0.0, 3)];
        assert!((skew(&lines) - 0.1).abs() < 0.01, "{}", skew(&lines));
        let order: Vec<String> = reading_order(lines.into_iter().rev().collect(), false).iter().map(|l| l.words[0].text.clone()).collect();
        assert_eq!(order, ["w100-0", "w160-0", "w220-0"]);
    }

    /// #103: every release package's layout puts the models where the installed app looks.
    /// Mirrors packaging/{windows/package.ps1,macos/package.sh,linux/package.sh,freebsd/package.sh}.
    /// A part cut out of a line for other models widens to the paper between words, but not over a
    /// word the page's model read surely: "py" (unsure) joins the unread "сский" after it; a sure
    /// "и" before them stays out.
    #[test]
    fn parts_widen_to_whole_words_but_not_over_sure_ones() {
        let w = 480.0f32;
        // Ink: "и" over 0-30, "русский" over 60-260 (read "py" over 60-100, nothing after),
        // "ok" over 300-340.
        let mut core = vec![0.0f32; 480];
        for (a, b) in [(0usize, 30usize), (60, 260), (300, 340)] {
            core[a..b].iter_mut().for_each(|d| *d = 1.0);
        }
        let g = |t: &str, x: f32, p: f32| rec::Glyph { text: t.into(), fu0: x / w, fu1: (x + 8.0) / w, prob: p };
        let space = |x: f32| rec::Glyph { text: " ".into(), fu0: x / w, fu1: x / w, prob: 1.0 };
        let glyphs =
            vec![g("и", 10.0, 0.99), space(40.0), g("p", 65.0, 0.6), g("y", 85.0, 0.6), space(280.0), g("o", 305.0, 0.99), g("k", 325.0, 0.99)];
        let line = rec::LineRead { confidence: rec::confidence(&glyphs), glyphs, ink: core.clone(), core, ..Default::default() };
        let installed = [Script::Main, Script::EastSlavic];
        // The unread ink after "py".
        let parts = snap_parts(std::slice::from_ref(&line), vec![(0, (110.0 / w, 255.0 / w))], Script::Main, &installed);
        let [(0, (a, b))] = parts.as_slice() else { panic!("{parts:?}") };
        // Out to the gap before "русский" (30-60) and after it (260-300), not over "и" or "ok".
        assert!(a * w > 30.0 && a * w < 60.0 && b * w > 260.0 && b * w < 300.0, "{} {}", a * w, b * w);
        // When "py" was read surely (a Latin word), the part stays clear of it.
        let mut sure = line.clone();
        sure.glyphs.iter_mut().filter(|x| x.text == "p" || x.text == "y").for_each(|x| x.prob = 0.99);
        let parts = snap_parts(std::slice::from_ref(&sure), vec![(0, (110.0 / w, 255.0 / w))], Script::Main, &installed);
        assert!(parts[0].1.0 * w > 93.0, "{parts:?}");

        // A sure "3" run into the doubtful word right of it (no paper between: a piece of that
        // word, "3" for the left of "औ") is cut out with it; one set off by a gap between words
        // stays clear of the part.
        let digit = |gap: usize| {
            let mut core = vec![0.0f32; 480];
            core[100..130].iter_mut().for_each(|d| *d = 1.0);
            core[130 + gap..300].iter_mut().for_each(|d| *d = 1.0);
            let glyphs = vec![g("3", 110.0, 0.99), space(129.0 + gap as f32 / 2.0), g("औ", 150.0 + gap as f32, 0.6), g("र", 250.0, 0.6)];
            rec::LineRead { confidence: rec::confidence(&glyphs), glyphs, ink: core.clone(), core, ..Default::default() }
        };
        let installed = [Script::Tamil, Script::Devanagari];
        let parts = snap_parts(&[digit(2)], vec![(0, (140.0 / w, 300.0 / w))], Script::Tamil, &installed);
        assert!(parts[0].1.0 * w < 100.0, "{parts:?}");
        let parts = snap_parts(&[digit(30)], vec![(0, (170.0 / w, 300.0 / w))], Script::Tamil, &installed);
        assert!(parts[0].1.0 * w > 118.0, "{parts:?}");
    }

    #[test]
    fn a_lines_em_is_measured_on_its_words() {
        // "abcd ef abcd": the long words' ink 103 pixels wide (2.168 ems in Helvetica, less the
        // bearings).
        let w = 600.0f32;
        let mut core = vec![0.0f32; 600];
        for (a, b) in [(10usize, 113usize), (140, 180), (220, 323)] {
            core[a..b].iter_mut().for_each(|d| *d = 1.0);
        }
        let g = |t: &str, x: f32| rec::Glyph { text: t.into(), fu0: x / w, fu1: (x + 8.0) / w, prob: 0.9 };
        let space = |x: f32| rec::Glyph { text: " ".into(), fu0: x / w, fu1: x / w, prob: 1.0 };
        let glyphs = vec![
            g("a", 15.0),
            g("b", 40.0),
            g("c", 65.0),
            g("d", 95.0),
            space(125.0),
            g("e", 145.0),
            g("f", 165.0),
            space(200.0),
            g("a", 225.0),
            g("b", 250.0),
            g("c", 275.0),
            g("d", 305.0),
        ];
        let line = rec::LineRead { confidence: 0.9, glyphs, ink: core.clone(), core, ..Default::default() };
        let (em, words) = line_em(&line).unwrap();
        let want = 103.0 / (helvetica_width("abcd", 1.0) as f32 - 2.0 * SIDE_BEARING);
        assert!(words == 2 && (em - want).abs() < 0.5, "{em} {want} {words}");
        assert_eq!(line_em(&rec::LineRead::default()), None);
    }

    #[test]
    fn finds_the_models_in_every_release_package_layout() {
        let base = std::env::temp_dir().join(format!("pdfcraft-ocr-layouts-{}", std::process::id()));
        let layouts = [
            ("windows", "PdfCraft", "PdfCraft/models"),
            ("macos", "PdfCraft.app/Contents/MacOS", "PdfCraft.app/Contents/Resources/models"),
            ("linux-deb-rpm", "usr/bin", "usr/share/pdfcraft/models"),
            ("linux-tar", "pdfcraft-1.0.0-linux-x86_64/bin", "pdfcraft-1.0.0-linux-x86_64/share/pdfcraft/models"),
            ("appimage", "PdfCraft.AppDir/usr/bin", "PdfCraft.AppDir/usr/share/pdfcraft/models"),
            ("flatpak", "app/bin", "app/share/pdfcraft/models"),
            ("freebsd", "usr/local/bin", "usr/local/share/pdfcraft/models"),
        ];
        for (name, exe_dir, models_dir) in layouts {
            let root = base.join(name);
            let (exe_dir, models_dir) = (root.join(exe_dir), root.join(models_dir));
            std::fs::create_dir_all(&exe_dir).unwrap();
            std::fs::create_dir_all(&models_dir).unwrap();
            let found = || Models::dirs_beside_exe(&exe_dir).iter().find_map(|d| Models::in_dir(d));
            assert_eq!(found(), None, "{name}: no models yet");
            for file in [DETECTION_MODEL, RECOGNITION_MODEL, RECOGNITION_DICT] {
                std::fs::write(models_dir.join(file), b"model").unwrap();
            }
            let models = found().unwrap_or_else(|| panic!("{name}: models in {} not found", models_dir.display()));
            assert_eq!(models.detection.canonicalize().unwrap(), models_dir.join(DETECTION_MODEL).canonicalize().unwrap(), "{name}");
            // Only the main model: the languages it reads, and no script pack.
            assert!(models.recognizer(Script::Main).is_some() && models.recognizer(Script::Korean).is_none(), "{name}");
            assert!(models.languages().contains(&"fr") && !models.languages().contains(&"ko"), "{name}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn missing_models_message_is_for_end_users() {
        let message = OcrError::NoModels.to_string();
        assert!(!message.contains("cargo") && message.contains("PDFCRAFT_MODELS"), "{message}");
        let message = OcrError::NoLanguageModel("Korean".into()).to_string();
        assert!(!message.contains("cargo") && message.contains("Korean"), "{message}");
    }

    /// The models, when installed (`cargo xtask models`).
    fn installed() -> Option<Ocr> {
        let Some(models) = Models::find() else {
            eprintln!("skipped: OCR models not installed");
            return None;
        };
        Some(Ocr::load(&models).unwrap())
    }

    /// End to end on rendered text, when the models are installed.
    #[test]
    fn reads_rendered_text() {
        let Some(ocr) = installed() else { return };
        let (w, h, px) = test_image::hello();
        let lines = ocr.recognize(&px, w, h).unwrap();
        // A wide gap can split a line into two boxes; the page reads in order either way.
        let text = lines.iter().map(Line::text).collect::<Vec<_>>().join(" ");
        assert!(text.find("HELL").is_some_and(|h| text.find("WOR").is_some_and(|w| h < w)), "{text:?}");
        let word = lines.iter().flat_map(|l| &l.words).find(|w| w.text.contains("HELL")).unwrap();
        assert!(word.rect[0] >= 10.0 && word.rect[0] < 60.0, "{word:?}");
    }

    /// Automatic detection picks the main model for Latin text, and every word carries a
    /// confidence; a crooked copy reads the same.
    #[test]
    fn detects_the_script_and_reports_confidence() {
        let Some(ocr) = installed() else { return };
        let (w, h, px) = test_image::hello();
        let page = ocr.recognize_page(&px, w, h, &Options::language(AUTO)).unwrap();
        assert_eq!(page.script, Some(Script::Main));
        let text = page.lines.iter().map(Line::text).collect::<Vec<_>>().join(" ");
        assert!(text.contains("HELL"), "{text:?}");
        assert!(page.confidence() > 0.5 && page.confidence() <= 1.0, "{}", page.confidence());
        assert!(page.words().all(|w| (0.0..=1.0).contains(&w.confidence)));
        assert!(page.low_confidence_words() <= page.words().count());
        // Accurate models that aren't installed are an error, not a silent fallback.
        if ocr.models().accurate() == (None, None) {
            let r = ocr.recognize_page(&px, w, h, &Options { accurate: true, ..Options::default() });
            assert!(matches!(r, Err(OcrError::NoAccurateModels)), "{r:?}");
        }
    }

    #[test]
    fn odd_image_shapes_never_panic() {
        let Some(ocr) = installed() else { return };
        for (w, h) in [(1u32, 1u32), (1, 3000), (3000, 1), (2, 2), (64, 7)] {
            let px = vec![0u8; (w * h) as usize];
            for language in ["en", AUTO, "ar"] {
                let _ = ocr.recognize_page(&px, w, h, &Options::language(language));
            }
            let noisy: Vec<u8> = (0..w * h * 3).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
            let _ = ocr.recognize_page(&noisy, w, h, &Options::language("en"));
        }
    }

    #[test]
    fn unknown_languages_and_empty_images_are_errors_not_panics() {
        let Some(ocr) = installed() else { return };
        assert!(matches!(ocr.recognize_language(&[255; 16], 2, 2, "xx"), Err(OcrError::UnknownLanguage(_))));
        assert!(matches!(ocr.recognize(&[], 0, 0), Err(OcrError::EmptyImage)));
        assert!(matches!(ocr.recognize(&[1, 2, 3], 7, 9), Err(OcrError::EmptyImage)));
        // A blank page reads as nothing.
        assert!(ocr.recognize(&vec![255u8; 200 * 100 * 4], 200, 100).unwrap().is_empty());
    }

    mod test_image {
        /// "HELLO WORLD" drawn with blocky 5×7 letters, 4 pixels per dot, black on white.
        pub fn hello() -> (u32, u32, Vec<u8>) {
            const GLYPHS: &[(char, [&str; 7])] = &[
                ('H', ["X...X", "X...X", "X...X", "XXXXX", "X...X", "X...X", "X...X"]),
                ('E', ["XXXXX", "X....", "X....", "XXXX.", "X....", "X....", "XXXXX"]),
                ('L', ["X....", "X....", "X....", "X....", "X....", "X....", "XXXXX"]),
                ('O', [".XXX.", "X...X", "X...X", "X...X", "X...X", "X...X", ".XXX."]),
                ('W', ["X...X", "X...X", "X...X", "X.X.X", "X.X.X", "XX.XX", "X...X"]),
                ('R', ["XXXX.", "X...X", "X...X", "XXXX.", "X.X..", "X..X.", "X...X"]),
                ('D', ["XXXX.", "X...X", "X...X", "X...X", "X...X", "X...X", "XXXX."]),
            ];
            let text = "HELLO WORLD";
            let (dot, x0, y0) = (4u32, 40u32, 40u32);
            let (w, h) = (x0 * 2 + text.len() as u32 * 6 * dot, y0 * 2 + 7 * dot);
            let mut px = vec![255u8; (w * h * 4) as usize];
            for (i, c) in text.chars().enumerate() {
                let Some((_, rows)) = GLYPHS.iter().find(|g| g.0 == c) else { continue };
                for (ry, row) in rows.iter().enumerate() {
                    for (rx, b) in row.bytes().enumerate() {
                        if b != b'X' {
                            continue;
                        }
                        for dy in 0..dot {
                            for dx in 0..dot {
                                let x = x0 + (i as u32 * 6 + rx as u32) * dot + dx;
                                let y = y0 + ry as u32 * dot + dy;
                                let o = ((y * w + x) * 4) as usize;
                                px[o..o + 3].copy_from_slice(&[0, 0, 0]);
                            }
                        }
                    }
                }
            }
            (w, h, px)
        }
    }
}
