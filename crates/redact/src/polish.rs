//! Zero-Metadata Deep Sanitize & Clean Document Polish.
//!
//! Produces a clean, publication-ready PDF with zero residual document metadata, zero XMP streams,
//! zero private application data, zero embedded image EXIF/IPTC/XMP/COM segments, zero internal
//! editor comments or marked-content tags, consolidated single-stream page contents, and a single
//! garbage-collected revision (`%%EOF`).
//!
//! Every [`polish_and_write`] call immediately runs [`verify_polished_pdf`] on the serialized
//! output bytes and returns a deterministic [`PolishAudit`] verification receipt.

use std::collections::{HashMap, HashSet, VecDeque};

use pdfcraft_content::{Op, Pieces, serialize_ops};
use pdfcraft_cos::{Dict, Document, ObjRef, Object, SaveOptions, Stream, write_full};

use crate::sanitize::{Hidden, remove_hidden};
use crate::{RedactError, page_streams};

/// Configuration for [`polish_document`] and [`polish_and_write`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolishOptions {
    /// Strip `/Info`, suppress `/ModDate`, and strip `/Metadata` XMP streams recursively from
    /// Catalog, Pages, XObjects, Images, Fonts, and all other reachable objects.
    pub strip_metadata: bool,
    /// Strip `/PieceInfo`, `/LastModified`, `/Thumb`, `/WebCapture`, `/SpiderInfo`.
    pub strip_private_data: bool,
    /// Strip internal editor comments (`%PdfCraft`), marked-content tags (`/PCMark`, `/PCAdded`,
    /// `/PCScanInk`, `/PCConf`, `/PCUndrawn`), normalize internal resource/font names, and
    /// consolidate fragmented `/Contents` arrays into one clean stream per page.
    pub strip_editor_markers: bool,
    /// Losslessly strip EXIF/XMP/IPTC/COM metadata from embedded JPEG (`DCTDecode`) and JPEG 2000
    /// (`JPXDecode`) image streams without re-encoding pixels.
    pub strip_image_metadata: bool,
    /// Flatten interactive form fields into page appearance and remove `/AcroForm` and comments.
    pub flatten_annotations_and_forms: bool,
    /// Remove hidden optional-content layers and their content.
    pub strip_hidden_layers: bool,
    /// Preserve invisible searchable text layers (render mode 3, e.g. from OCR/handwriting
    /// extraction) while still stripping editor tags and normalizing resource names. When `false`,
    /// invisible text is removed completely.
    pub keep_searchable_text: bool,
    /// Strip embedded file attachments, links, actions, and JavaScript.
    pub strip_attachments_and_scripts: bool,
    /// Strip document bookmarks (`/Outlines`).
    pub strip_bookmarks: bool,
    /// Reset trailer `/ID` to a fresh content-derived neutral identifier with no link to earlier
    /// revisions.
    pub reset_document_id: bool,
}

impl Default for PolishOptions {
    fn default() -> Self {
        Self {
            strip_metadata: true,
            strip_private_data: true,
            strip_editor_markers: true,
            strip_image_metadata: true,
            flatten_annotations_and_forms: true,
            strip_hidden_layers: true,
            keep_searchable_text: true,
            strip_attachments_and_scripts: true,
            strip_bookmarks: false,
            reset_document_id: true,
        }
    }
}

impl PolishOptions {
    /// Strictest sanitization profile: also strips hidden text layers and bookmarks.
    pub fn maximum() -> Self {
        Self { keep_searchable_text: false, strip_bookmarks: true, ..Self::default() }
    }
}

/// Summary of everything removed or normalized during [`polish_document`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PolishReport {
    pub info_entries_removed: usize,
    pub xmp_streams_removed: usize,
    pub private_data_removed: usize,
    pub thumbnails_removed: usize,
    pub editor_markers_removed: usize,
    pub resources_normalized: usize,
    pub pages_consolidated: usize,
    pub image_metadata_segments_removed: usize,
    pub hidden_items_removed: usize,
}

/// Deterministic post-write byte-level & COS-graph verification receipt returned by
/// [`verify_polished_pdf`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PolishAudit {
    /// `true` when zero metadata, zero editor markers, zero image EXIF/IPTC/XMP segments, zero
    /// private data, zero thumbnails, single `%%EOF`, and consolidated streams are all verified.
    pub passed: bool,
    pub pages: usize,
    pub output_bytes: usize,
    pub eof_count: usize,
    pub info_keys: usize,
    pub xmp_streams: usize,
    pub piece_info_count: usize,
    pub thumbnails_remaining: usize,
    pub editor_markers: usize,
    pub image_metadata_segments: usize,
    pub multi_stream_pages: usize,
    pub annotations_remaining: usize,
    pub form_fields_remaining: usize,
    pub attachments_remaining: usize,
    pub javascript_remaining: usize,
}

/// Known internal editor dictionary keys that must not survive a clean polish.
const EDITOR_DICT_KEYS: &[&[u8]] = &[b"PCMark", b"PCAdded", b"PCUndrawn", b"PCScanInk", b"PCConf"];

/// Private-data / timestamp / thumbnail keys stripped from reachable dictionaries.
const PRIVATE_DICT_KEYS: &[&[u8]] = &[b"PieceInfo", b"LastModified", b"SpiderInfo", b"WebCapture", b"Thumb"];

/// Marked-content tags that wrap internal editor metadata (contents kept, wrapper stripped).
const EDITOR_MC_TAGS: &[&[u8]] = &[b"PCScanInk", b"PCAdded"];

/// Substrings that identify internal editor comments, markers, or generated names.
const EDITOR_MARKER_PATTERNS: &[&[u8]] = &[
    b"PdfCraft",
    b"pdfcraft",
    b"FerricPDF",
    b"ferricpdf",
    b"/PCMark",
    b"/PCAdded",
    b"/PCScanInk",
    b"/PCConf",
    b"/PCUndrawn",
    b"/PCHelv",
    b"/PCTimes",
    b"/PCCour",
    b"/PCOcr",
    b"/PCScan",
    b"/PCPic",
];

fn collect_refs(o: &Object, out: &mut Vec<ObjRef>) {
    match o {
        Object::Ref(r) => out.push(*r),
        Object::Array(a) => {
            for item in a {
                collect_refs(item, out);
            }
        }
        Object::Dict(d) => {
            for (_, v) in d.iter() {
                collect_refs(v, out);
            }
        }
        Object::Stream(s) => {
            for (_, v) in s.dict.iter() {
                collect_refs(v, out);
            }
        }
        _ => {}
    }
}

/// Breadth-first list of every indirect object reachable from the document's `/Root`.
fn reachable_from_root(doc: &Document) -> Vec<ObjRef> {
    let mut visited = HashSet::new();
    let mut order = Vec::new();
    let mut queue = VecDeque::new();
    if let Some(root) = doc.root() {
        queue.push_back(root);
    }
    let mut refs = Vec::new();
    while let Some(r) = queue.pop_front() {
        if !visited.insert(r) {
            continue;
        }
        let obj = doc.get(r);
        if matches!(*obj, Object::Null) {
            continue;
        }
        order.push(r);
        refs.clear();
        collect_refs(&obj, &mut refs);
        for next in &refs {
            if !visited.contains(next) {
                queue.push_back(*next);
            }
        }
    }
    order
}

fn is_editor_resource_name(name: &[u8]) -> bool {
    name.starts_with(b"PC")
        && (name == b"PCHelv"
            || name == b"PCTimes"
            || name == b"PCCour"
            || name.starts_with(b"PCScan")
            || name.starts_with(b"PCOcr")
            || name.starts_with(b"PCPic")
            || name.starts_with(b"PCMark")
            || name.starts_with(b"PCShape")
            || name.starts_with(b"PCGs")
            || name.starts_with(b"PCImg")
            || name.starts_with(b"PCFm")
            || name.starts_with(b"PCAdded"))
}

fn is_editor_font_name(name: &[u8]) -> bool {
    contains_bytes(name, b"PdfCraft") || contains_bytes(name, b"FerricPDF") || name.starts_with(b"PCOcr") || name.starts_with(b"PCScan")
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn clean_dict_inline(d: &mut Dict, opts: &PolishOptions, report: &mut PolishReport) -> bool {
    let mut changed = false;
    if opts.strip_metadata && d.remove(b"Metadata").is_some() {
        report.xmp_streams_removed += 1;
        changed = true;
    }
    if opts.strip_private_data {
        for &key in PRIVATE_DICT_KEYS {
            if d.remove(key).is_some() {
                if key == b"Thumb" {
                    report.thumbnails_removed += 1;
                } else {
                    report.private_data_removed += 1;
                }
                changed = true;
            }
        }
    }
    if opts.strip_editor_markers {
        for &key in EDITOR_DICT_KEYS {
            if d.remove(key).is_some() {
                report.editor_markers_removed += 1;
                changed = true;
            }
        }
        // Normalize internal generated font names (`PdfCraftShaped-Regular`, `PCOcr*`, etc.)
        for key in [&b"BaseFont"[..], b"FontName"] {
            if let Some(name) = d.name(key).map(<[u8]>::to_vec)
                && is_editor_font_name(&name)
            {
                let replacement = if let Some(plus) = name.iter().position(|&b| b == b'+') {
                    let mut out = name[..=plus].to_vec();
                    out.extend_from_slice(b"Sans");
                    out
                } else {
                    b"FNT001".to_vec()
                };
                d.set(key.to_vec(), Object::Name(replacement));
                report.editor_markers_removed += 1;
                changed = true;
            }
        }
    }
    // Recurse into inline sub-dictionaries and arrays.
    let keys: Vec<Vec<u8>> = d.iter().map(|(k, _)| k.clone()).collect();
    for k in keys {
        if let Some(v) = d.get(&k).cloned() {
            let mut v = v;
            if clean_object_inline(&mut v, opts, report) {
                d.set(k, v);
                changed = true;
            }
        }
    }
    changed
}

fn clean_object_inline(o: &mut Object, opts: &PolishOptions, report: &mut PolishReport) -> bool {
    match o {
        Object::Dict(d) => clean_dict_inline(d, opts, report),
        Object::Array(a) => {
            let mut changed = false;
            for item in a.iter_mut() {
                changed |= clean_object_inline(item, opts, report);
            }
            changed
        }
        Object::Stream(s) => clean_dict_inline(&mut s.dict, opts, report),
        _ => false,
    }
}

/// Losslessly strip EXIF (`APP1`), IPTC/Photoshop (`APP13`), PictureInfo (`APP12`), other
/// application metadata (`APP3..=APP11`, `APP15`), and `COM` comment segments from a JPEG stream.
/// Preserves `APP0` (`JFIF`), `APP2` ICC colour profiles (`ICC_PROFILE\0`), `APP14` Adobe colour
/// transform markers (required by CMYK/YCCK decoders), quantization/Huffman tables, and the
/// entropy-coded scan data untouched.
///
/// Returns `(cleaned_bytes, segments_removed)`. Returns original bytes untouched if input is not a
/// valid JPEG (`FF D8`).
pub fn strip_jpeg_metadata(data: &[u8]) -> (Vec<u8>, usize) {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return (data.to_vec(), 0);
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&[0xFF, 0xD8]);
    let mut pos = 2usize;
    let mut removed = 0usize;
    while pos < data.len() {
        // Skip any fill bytes before a marker.
        if data[pos] != 0xFF {
            // Unexpected non-marker before SOS: abort cleanly and preserve original.
            return (data.to_vec(), 0);
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            break;
        }
        let marker = data[pos];
        pos += 1;
        // Standalone markers without a length field.
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            out.push(0xFF);
            out.push(marker);
            continue;
        }
        if marker == 0xD9 {
            // EOI
            out.push(0xFF);
            out.push(0xD9);
            break;
        }
        if pos + 2 > data.len() {
            return (data.to_vec(), 0);
        }
        let seg_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > data.len() {
            return (data.to_vec(), 0);
        }
        let payload = &data[pos + 2..pos + seg_len];
        if marker == 0xDA {
            // SOS: copy SOS header and all remaining entropy-coded data + trailing markers verbatim.
            out.push(0xFF);
            out.push(0xDA);
            out.extend_from_slice(&data[pos..]);
            return (out, removed);
        }
        let strip = match marker {
            // APP1 (EXIF / XMP / Adobe XMP ext), APP3..=APP13 (Meta/IPTC/Photoshop/Ducky), APP15, COM
            0xE1 | 0xE3..=0xED | 0xEF | 0xFE => true,
            // APP2: keep ONLY ICC colour profiles (`ICC_PROFILE\0`); strip FlashPix/MPF/other APP2.
            0xE2 => !payload.starts_with(b"ICC_PROFILE\0"),
            // APP14: keep Adobe colour-transform marker (critical for CMYK/YCCK rendering).
            0xEE => !payload.starts_with(b"Adobe"),
            _ => false,
        };
        if strip {
            removed += 1;
        } else {
            out.push(0xFF);
            out.push(marker);
            out.extend_from_slice(&data[pos..pos + seg_len]);
        }
        pos += seg_len;
    }
    (out, removed)
}

/// Count metadata segments that [`strip_jpeg_metadata`] would remove from a JPEG stream.
pub fn count_jpeg_metadata_segments(data: &[u8]) -> usize {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return 0;
    }
    let mut pos = 2usize;
    let mut count = 0usize;
    while pos < data.len() {
        if data[pos] != 0xFF {
            return count;
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            break;
        }
        let marker = data[pos];
        pos += 1;
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if pos + 2 > data.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > data.len() {
            break;
        }
        let payload = &data[pos + 2..pos + seg_len];
        let is_meta = match marker {
            0xE1 | 0xE3..=0xED | 0xEF | 0xFE => true,
            0xE2 => !payload.starts_with(b"ICC_PROFILE\0"),
            0xEE => !payload.starts_with(b"Adobe"),
            _ => false,
        };
        if is_meta {
            count += 1;
        }
        pos += seg_len;
    }
    count
}

/// Losslessly strip XML/XMP (`xml `, `uuid`, `uinf`) top-level boxes from a JP2 (`JPXDecode`) file.
/// Preserves raw J2K codestreams (`FF 4F FF 51`) and all image/colour boxes untouched.
pub fn strip_jp2_metadata(data: &[u8]) -> (Vec<u8>, usize) {
    // JP2 signature box: 00 00 00 0C 6A 50 20 20 0D 0A 87 0A
    const JP2_SIG: &[u8; 12] = b"\x00\x00\x00\x0cjP  \r\n\x87\n";
    if data.len() < 12 || &data[..12] != JP2_SIG {
        return (data.to_vec(), 0);
    }
    let mut out = Vec::with_capacity(data.len());
    let mut pos = 0usize;
    let mut removed = 0usize;
    while pos + 8 <= data.len() {
        let lbox = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let tbox = &data[pos + 4..pos + 8];
        let box_len = if lbox == 0 {
            data.len() - pos
        } else if lbox == 1 {
            if pos + 16 > data.len() {
                return (data.to_vec(), 0);
            }
            let ext = u64::from_be_bytes([
                data[pos + 8],
                data[pos + 9],
                data[pos + 10],
                data[pos + 11],
                data[pos + 12],
                data[pos + 13],
                data[pos + 14],
                data[pos + 15],
            ]);
            match usize::try_from(ext) {
                Ok(n) if n >= 16 && pos + n <= data.len() => n,
                _ => return (data.to_vec(), 0),
            }
        } else if lbox >= 8 && pos + lbox <= data.len() {
            lbox
        } else {
            return (data.to_vec(), 0);
        };
        if matches!(tbox, b"xml " | b"uuid" | b"uinf") {
            removed += 1;
        } else {
            out.extend_from_slice(&data[pos..pos + box_len]);
        }
        pos += box_len;
    }
    (out, removed)
}

/// Count strippable XML/UUID metadata boxes in a JP2 stream.
pub fn count_jp2_metadata_boxes(data: &[u8]) -> usize {
    const JP2_SIG: &[u8; 12] = b"\x00\x00\x00\x0cjP  \r\n\x87\n";
    if data.len() < 12 || &data[..12] != JP2_SIG {
        return 0;
    }
    let mut pos = 0usize;
    let mut count = 0usize;
    while pos + 8 <= data.len() {
        let lbox = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let tbox = &data[pos + 4..pos + 8];
        let box_len = if lbox == 0 {
            data.len() - pos
        } else if lbox == 1 {
            if pos + 16 > data.len() {
                break;
            }
            let ext = u64::from_be_bytes([
                data[pos + 8],
                data[pos + 9],
                data[pos + 10],
                data[pos + 11],
                data[pos + 12],
                data[pos + 13],
                data[pos + 14],
                data[pos + 15],
            ]);
            match usize::try_from(ext) {
                Ok(n) if n >= 16 && pos + n <= data.len() => n,
                _ => break,
            }
        } else if lbox >= 8 && pos + lbox <= data.len() {
            lbox
        } else {
            break;
        };
        if matches!(tbox, b"xml " | b"uuid" | b"uinf") {
            count += 1;
        }
        pos += box_len;
    }
    count
}

fn stream_first_filter(doc: &Document, dict: &Dict) -> Option<Vec<u8>> {
    let f = doc.resolve(dict.get(b"Filter")?);
    match &*f {
        Object::Name(n) => Some(n.clone()),
        Object::Array(a) => a.first().and_then(|o| doc.resolve(o).as_name().map(<[u8]>::to_vec)),
        _ => None,
    }
}

/// Resource name remap tables for one `/Resources` dictionary (by sub-dictionary category).
#[derive(Default)]
struct ResourceRenames {
    font: HashMap<Vec<u8>, Vec<u8>>,
    xobject: HashMap<Vec<u8>, Vec<u8>>,
    extgstate: HashMap<Vec<u8>, Vec<u8>>,
    properties: HashMap<Vec<u8>, Vec<u8>>,
}

impl ResourceRenames {
    fn is_empty(&self) -> bool {
        self.font.is_empty() && self.xobject.is_empty() && self.extgstate.is_empty() && self.properties.is_empty()
    }
}

fn normalize_resource_subdict(doc: &Document, res: &mut Dict, subkey: &[u8], prefix: &str, report: &mut PolishReport) -> HashMap<Vec<u8>, Vec<u8>> {
    let Some(mut sub) = res.get(subkey).and_then(|o| doc.resolve(o).as_dict().cloned()) else {
        return HashMap::new();
    };
    let existing: HashSet<Vec<u8>> = sub.iter().map(|(k, _)| k.clone()).collect();
    let to_rename: Vec<Vec<u8>> = sub.iter().map(|(k, _)| k.clone()).filter(|k| is_editor_resource_name(k)).collect();
    if to_rename.is_empty() {
        return HashMap::new();
    }
    let mut map = HashMap::new();
    let mut used = existing;
    let mut counter = 1usize;
    for old_name in to_rename {
        let new_name = loop {
            let cand = format!("{prefix}{counter}").into_bytes();
            counter += 1;
            if !used.contains(&cand) {
                used.insert(cand.clone());
                break cand;
            }
        };
        if let Some(val) = sub.remove(&old_name) {
            sub.set(new_name.clone(), val);
            map.insert(old_name, new_name);
            report.resources_normalized += 1;
        }
    }
    if !map.is_empty() {
        res.set(subkey.to_vec(), Object::Dict(sub));
    }
    map
}

fn normalize_resources(doc: &Document, res: &mut Dict, report: &mut PolishReport) -> ResourceRenames {
    ResourceRenames {
        font: normalize_resource_subdict(doc, res, b"Font", "F", report),
        xobject: normalize_resource_subdict(doc, res, b"XObject", "X", report),
        extgstate: normalize_resource_subdict(doc, res, b"ExtGState", "GS", report),
        properties: normalize_resource_subdict(doc, res, b"Properties", "MC", report),
    }
}

/// Clean a content stream: strips comments (via operator parse/re-serialize), unwraps internal
/// editor marked-content blocks (`/PCScanInk`, `/PCAdded`), removes editor keys (`/PCMark`,
/// `/PCConf`) from remaining `BDC` property dicts, and applies any resource name remappings.
fn clean_content_ops(raw: &[u8], renames: &ResourceRenames, report: &mut PolishReport) -> Vec<u8> {
    let parsed = pdfcraft_content::parse(raw);
    let mut out_ops: Vec<Op> = Vec::with_capacity(parsed.ops.len());
    // Track stack of open BMC/BDC frames: `true` means this frame was stripped so its matching
    // `EMC` must also be dropped.
    let mut mc_stripped_stack: Vec<bool> = Vec::new();
    for mut op in parsed.ops {
        let name_bytes = op.op.as_slice();
        if name_bytes == b"BMC" {
            let strip_mc = op.name(0).is_some_and(|tag| EDITOR_MC_TAGS.contains(&tag));
            mc_stripped_stack.push(strip_mc);
            if strip_mc {
                report.editor_markers_removed += 1;
                continue;
            }
        } else if name_bytes == b"BDC" {
            let tag_is_editor = op.name(0).is_some_and(|tag| EDITOR_MC_TAGS.contains(&tag));
            if tag_is_editor {
                mc_stripped_stack.push(true);
                report.editor_markers_removed += 1;
                continue;
            }
            // Check inline properties dictionary (operand 1) for `/PCMark` / `/PCConf`.
            let mut stripped_whole = false;
            if let Some(Object::Dict(d)) = op.operands.get_mut(1) {
                let mut touched = false;
                for &k in EDITOR_DICT_KEYS {
                    if d.remove(k).is_some() {
                        report.editor_markers_removed += 1;
                        touched = true;
                    }
                }
                if touched && d.is_empty() {
                    // Empty Span/Artifact wrapper that existed solely to carry `/PCConf` or `/PCMark`.
                    stripped_whole = true;
                }
            } else if let Some(Object::Name(prop_name)) = op.operands.get_mut(1)
                && let Some(new_name) = renames.properties.get(prop_name)
            {
                *prop_name = new_name.clone();
            }
            mc_stripped_stack.push(stripped_whole);
            if stripped_whole {
                continue;
            }
        } else if name_bytes == b"EMC" {
            if let Some(true) = mc_stripped_stack.pop() {
                continue;
            }
        } else if !renames.is_empty() {
            match name_bytes {
                b"Tf" => {
                    if let Some(Object::Name(n)) = op.operands.first_mut()
                        && let Some(new_n) = renames.font.get(n)
                    {
                        *n = new_n.clone();
                    }
                }
                b"Do" => {
                    if let Some(Object::Name(n)) = op.operands.first_mut()
                        && let Some(new_n) = renames.xobject.get(n)
                    {
                        *n = new_n.clone();
                    }
                }
                b"gs" => {
                    if let Some(Object::Name(n)) = op.operands.first_mut()
                        && let Some(new_n) = renames.extgstate.get(n)
                    {
                        *n = new_n.clone();
                    }
                }
                _ => {}
            }
        }
        out_ops.push(op);
    }
    serialize_ops(&out_ops)
}

/// Deeply sanitize and polish `doc` in place according to `opts`. Marks the document as requiring
/// a full rewrite so earlier incremental revisions cannot survive.
pub fn polish_document(doc: &mut Document, opts: &PolishOptions) -> Result<PolishReport, RedactError> {
    let mut report = PolishReport::default();

    // 1. Standard hidden-information sanitization pass.
    let mut categories = Vec::new();
    if opts.strip_metadata {
        categories.push(Hidden::Metadata);
    }
    if opts.strip_private_data {
        categories.push(Hidden::PrivateData);
    }
    if opts.flatten_annotations_and_forms {
        categories.push(Hidden::Comments);
        categories.push(Hidden::FormFields);
    }
    if opts.strip_hidden_layers {
        categories.push(Hidden::HiddenLayers);
    }
    if !opts.keep_searchable_text {
        categories.push(Hidden::HiddenText);
    }
    if opts.strip_attachments_and_scripts {
        categories.push(Hidden::Attachments);
        categories.push(Hidden::LinksActionsScripts);
    }
    if opts.strip_bookmarks {
        categories.push(Hidden::Bookmarks);
    }

    if opts.strip_metadata {
        let info_len = doc.trailer().get(b"Info").and_then(|i| doc.resolve(i).as_dict().map(|d| d.len())).unwrap_or(0);
        report.info_entries_removed += info_len;
        if let Some(root) = doc.root()
            && doc.get(root).as_dict().is_some_and(|d| d.contains(b"Metadata"))
        {
            report.xmp_streams_removed += 1;
        }
        report.xmp_streams_removed += pdfcraft_model::pages(doc).iter().filter(|p| p.dict.contains(b"Metadata")).count();
        doc.trailer_mut().remove(b"Info");
    }

    if !categories.is_empty() {
        match remove_hidden(doc, &categories) {
            Ok(removed) => {
                report.hidden_items_removed = removed.iter().map(|(_, n)| *n).sum();
            }
            Err(RedactError::NothingToApply) => {}
            Err(e) => return Err(e),
        }
    }

    // 2. Flatten/remove any remaining annotations (including Redact/Popup) if requested.
    if opts.flatten_annotations_and_forms {
        for p in pdfcraft_model::pages(doc) {
            if p.dict.contains(b"Annots") {
                doc.update_dict(p.obj, |d| {
                    d.remove(b"Annots");
                })?;
            }
        }
    }

    // 3. Walk EVERY reachable indirect object from `/Root`: strip deep `/Metadata`, `/PieceInfo`,
    //    `/Thumb`, `/LastModified`, internal editor keys/font names, and image EXIF/IPTC/XMP/COM.
    let objects = reachable_from_root(doc);
    for r in objects {
        let obj = (*doc.get(r)).clone();
        match obj {
            Object::Dict(mut d) => {
                if clean_dict_inline(&mut d, opts, &mut report) {
                    doc.set(r, Object::Dict(d));
                }
            }
            Object::Stream(mut s) => {
                let mut changed = clean_dict_inline(&mut s.dict, opts, &mut report);
                let is_image = s.dict.name(b"Subtype") == Some(b"Image");
                if opts.strip_image_metadata && is_image {
                    match stream_first_filter(doc, &s.dict).as_deref() {
                        Some(b"DCTDecode") => {
                            let (cleaned, n) = strip_jpeg_metadata(&s.raw);
                            if n > 0 {
                                s.raw = cleaned.into();
                                s.dict.set(b"Length".to_vec(), Object::Int(s.raw.len() as i64));
                                report.image_metadata_segments_removed += n;
                                changed = true;
                            }
                        }
                        Some(b"JPXDecode") => {
                            let (cleaned, n) = strip_jp2_metadata(&s.raw);
                            if n > 0 {
                                s.raw = cleaned.into();
                                s.dict.set(b"Length".to_vec(), Object::Int(s.raw.len() as i64));
                                report.image_metadata_segments_removed += n;
                                changed = true;
                            }
                        }
                        _ => {}
                    }
                }
                let is_form = s.dict.name(b"Subtype") == Some(b"Form");
                if opts.strip_editor_markers
                    && is_form
                    && let Ok(decoded) = s.decoded()
                {
                    let mut res = s.dict.get(b"Resources").and_then(|o| doc.resolve(o).as_dict().cloned());
                    let renames = match res.as_mut() {
                        Some(rd) => normalize_resources(doc, rd, &mut report),
                        None => ResourceRenames::default(),
                    };
                    let has_marker = EDITOR_MARKER_PATTERNS.iter().any(|p| contains_bytes(&decoded, p)) || contains_bytes(&decoded, b"%");
                    if !renames.is_empty() || has_marker {
                        let cleaned = clean_content_ops(&decoded, &renames, &mut report);
                        if let Some(rd) = res {
                            s.dict.set(b"Resources".to_vec(), Object::Dict(rd));
                        }
                        s.dict.remove(b"Filter");
                        s.dict.remove(b"DecodeParms");
                        s.dict.remove(b"Length");
                        s = Stream::flate(s.dict, &cleaned);
                        changed = true;
                    }
                }
                if changed {
                    doc.set(r, Object::Stream(s));
                }
            }
            Object::Array(mut a) => {
                let mut changed = false;
                for item in a.iter_mut() {
                    changed |= clean_object_inline(item, opts, &mut report);
                }
                if changed {
                    doc.set(r, Object::Array(a));
                }
            }
            _ => {}
        }
    }

    // 4. Clean and consolidate every page's `/Contents` into one single Flate stream + clean
    //    `/Resources`.
    if opts.strip_editor_markers {
        let pages = pdfcraft_model::pages(doc);
        for (pi, page) in pages.into_iter().enumerate() {
            let Ok((list, data)) = page_streams(doc, &page.dict, pi) else { continue };
            let mut res = page.dict.get(b"Resources").and_then(|o| doc.resolve(o).as_dict().cloned()).unwrap_or_default();
            let renames = normalize_resources(doc, &mut res, &mut report);
            let pieces = Pieces::join(&data);
            let joined = pieces.data();
            let has_comment_or_marker = contains_bytes(joined, b"%") || EDITOR_MARKER_PATTERNS.iter().any(|p| contains_bytes(joined, p));
            let needs_rewrite = list.len() > 1 || !renames.is_empty() || has_comment_or_marker;
            if !needs_rewrite {
                continue;
            }
            let cleaned = clean_content_ops(joined, &renames, &mut report);
            let new_stream = doc.add(Object::Stream(Stream::flate(Dict::new(), &cleaned)));
            doc.update_dict(page.obj, |d| {
                d.set(b"Contents".to_vec(), Object::Ref(new_stream));
                if !renames.is_empty() {
                    d.set(b"Resources".to_vec(), Object::Dict(res));
                }
            })?;
            report.pages_consolidated += 1;
        }
    }

    // 5. Reset trailer `/Info` & `/ID` and require a full garbage-collected rewrite.
    if opts.strip_metadata {
        doc.trailer_mut().remove(b"Info");
    }
    if opts.reset_document_id {
        doc.trailer_mut().remove(b"ID");
    }
    doc.require_full_save();
    Ok(report)
}

/// Polish a clone of `doc`, write it via full garbage-collected serialization with ZERO `/ModDate`
/// and ZERO `/Info`, and immediately verify the resulting PDF bytes with [`verify_polished_pdf`].
pub fn polish_and_write(doc: &Document, opts: &PolishOptions) -> Result<(Vec<u8>, PolishReport, PolishAudit), RedactError> {
    let mut work = doc.clone();
    let report = polish_document(&mut work, opts)?;
    // Neutral content-based seed when generating a fresh `/ID`.
    let seed = 0x9E37_79B9_7F4A_7C15u64 ^ (pdfcraft_model::pages(&work).len() as u64).wrapping_mul(0x517C_C1B7_2722_0A95);
    let save_opts = SaveOptions { mod_date: None, id_seed: seed, object_streams: true };
    let bytes = write_full(&work, &save_opts)?;
    let audit = verify_polished_pdf(&bytes)?;
    Ok((bytes, report, audit))
}

fn count_eof_markers(bytes: &[u8]) -> usize {
    bytes.windows(5).filter(|w| *w == b"%%EOF").count()
}

fn count_editor_markers_in_bytes(bytes: &[u8]) -> usize {
    EDITOR_MARKER_PATTERNS.iter().map(|pat| bytes.windows(pat.len()).filter(|w| *w == *pat).count()).sum()
}

fn audit_dict_inline(d: &Dict, audit: &mut PolishAudit) {
    if d.contains(b"Metadata") {
        audit.xmp_streams += 1;
    }
    for &key in PRIVATE_DICT_KEYS {
        if d.contains(key) {
            if key == b"Thumb" {
                audit.thumbnails_remaining += 1;
            } else {
                audit.piece_info_count += 1;
            }
        }
    }
    for &key in EDITOR_DICT_KEYS {
        if d.contains(key) {
            audit.editor_markers += 1;
        }
    }
    for key in [&b"BaseFont"[..], b"FontName"] {
        if let Some(name) = d.name(key)
            && is_editor_font_name(name)
        {
            audit.editor_markers += 1;
        }
    }
    for (k, v) in d.iter() {
        if is_editor_resource_name(k) {
            audit.editor_markers += 1;
        }
        audit_object_inline(v, audit);
    }
}

fn audit_object_inline(o: &Object, audit: &mut PolishAudit) {
    match o {
        Object::Dict(d) => audit_dict_inline(d, audit),
        Object::Array(a) => {
            for item in a {
                audit_object_inline(item, audit);
            }
        }
        Object::Stream(s) => audit_dict_inline(&s.dict, audit),
        _ => {}
    }
}

/// Independently reopen `bytes` from scratch and run a strict byte-level + object-graph
/// verification audit proving whether any metadata, XMP, EXIF, private data, editor markers,
/// thumbnails, or incremental revisions remain.
pub fn verify_polished_pdf(bytes: &[u8]) -> Result<PolishAudit, RedactError> {
    let doc = Document::open(std::sync::Arc::new(bytes.to_vec()))?;
    let pages = pdfcraft_model::pages(&doc);
    let mut audit =
        PolishAudit { passed: false, pages: pages.len(), output_bytes: bytes.len(), eof_count: count_eof_markers(bytes), ..PolishAudit::default() };

    // 1. Trailer `/Info` check.
    if let Some(info_obj) = doc.trailer().get(b"Info") {
        audit.info_keys = doc.resolve(info_obj).as_dict().map_or(1, |d| d.len().max(1));
    }

    // 2. Raw-byte scan for any surviving editor markers in uncompressed PDF syntax.
    audit.editor_markers += count_editor_markers_in_bytes(bytes);

    // 3. Walk all reachable objects from `/Root`.
    for r in reachable_from_root(&doc) {
        let obj = doc.get(r);
        audit_object_inline(&obj, &mut audit);
        if let Object::Stream(s) = &*obj {
            if s.dict.name(b"Subtype") == Some(b"Image") {
                match stream_first_filter(&doc, &s.dict).as_deref() {
                    Some(b"DCTDecode") => audit.image_metadata_segments += count_jpeg_metadata_segments(&s.raw),
                    Some(b"JPXDecode") => audit.image_metadata_segments += count_jp2_metadata_boxes(&s.raw),
                    _ => {}
                }
            } else if let Ok(decoded) = s.decoded() {
                audit.editor_markers += count_editor_markers_in_bytes(&decoded);
            }
        }
    }

    // 4. Page-level checks: multi-stream `/Contents` and remaining annotations.
    for page in &pages {
        if let Some(c) = page.dict.get(b"Contents")
            && let Object::Array(arr) = &*doc.resolve(c)
            && arr.len() > 1
        {
            audit.multi_stream_pages += 1;
        }
        audit.annotations_remaining += crate::annots_of(&doc, &page.dict).len();
    }

    // 5. Forms, attachments, and scripts via existing scanner.
    for (cat, n) in crate::sanitize::scan(&doc) {
        match cat {
            Hidden::FormFields => audit.form_fields_remaining = n,
            Hidden::Attachments => audit.attachments_remaining = n,
            Hidden::LinksActionsScripts => audit.javascript_remaining = n,
            _ => {}
        }
    }

    audit.passed = audit.eof_count == 1
        && audit.info_keys == 0
        && audit.xmp_streams == 0
        && audit.piece_info_count == 0
        && audit.thumbnails_remaining == 0
        && audit.editor_markers == 0
        && audit.image_metadata_segments == 0
        && audit.multi_stream_pages == 0;

    Ok(audit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfcraft_cos::PdfString;

    fn make_dirty_pdf() -> Document {
        let mut doc = Document::new_empty();
        // Minimal fake JPEG containing APP0 (JFIF), APP1 (EXIF), APP13 (Photoshop), COM, and SOS + EOI.
        let mut jpeg = Vec::new();
        jpeg.extend_from_slice(&[0xFF, 0xD8]);
        // APP0 JFIF (must be kept)
        jpeg.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x08, b'J', b'F', b'I', b'F', 0, 1]);
        // APP1 EXIF (must be stripped)
        jpeg.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x0A, b'E', b'x', b'i', b'f', 0, 0, b'T', b'E']);
        // APP13 Photoshop IPTC (must be stripped)
        jpeg.extend_from_slice(&[0xFF, 0xED, 0x00, 0x06, b'I', b'P', b'T', b'C']);
        // COM comment (must be stripped)
        jpeg.extend_from_slice(&[0xFF, 0xFE, 0x00, 0x07, b'H', b'e', b'l', b'l', b'o']);
        // SOS + dummy entropy data + EOI (must stay verbatim)
        jpeg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x04, 0x01, 0x02, 0xAA, 0xBB, 0xFF, 0xD9]);

        let xmp = doc.add(Object::Stream(Stream::flate(Dict::new(), b"<x:xmpmeta>SecretAuthor</x:xmpmeta>")));
        let mut img_dict = Dict::new();
        img_dict.set(b"Type".to_vec(), Object::name("XObject"));
        img_dict.set(b"Subtype".to_vec(), Object::name("Image"));
        img_dict.set(b"Width".to_vec(), Object::Int(1));
        img_dict.set(b"Height".to_vec(), Object::Int(1));
        img_dict.set(b"ColorSpace".to_vec(), Object::name("DeviceRGB"));
        img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
        img_dict.set(b"Filter".to_vec(), Object::name("DCTDecode"));
        img_dict.set(b"Metadata".to_vec(), Object::Ref(xmp));
        img_dict.set(b"Length".to_vec(), Object::Int(jpeg.len() as i64));
        let img_ref = doc.add(Object::Stream(Stream { dict: img_dict, raw: jpeg.into() }));

        let mut font_dict = Dict::new();
        font_dict.set(b"Type".to_vec(), Object::name("Font"));
        font_dict.set(b"Subtype".to_vec(), Object::name("Type1"));
        font_dict.set(b"BaseFont".to_vec(), Object::name("ABCDEF+PdfCraftShaped-Regular"));
        let font_ref = doc.add(Object::Dict(font_dict));

        // Fragmented content streams with `%PdfCraft` comments, `/PCScanInk`, `/PCMark`, `/PCHelv`.
        let s1 = doc.add(Object::Stream(Stream::flate(
            Dict::new(),
            b"q %PdfCraft\n/PCScanInk <</Size 12>> BDC\nBT /PCHelv 12 Tf (Hi) Tj ET\nEMC\nQ %PdfCraft\n",
        )));
        let mut s2_dict = Dict::new();
        s2_dict.set(b"PCMark".to_vec(), Object::name("Added"));
        let s2 = doc.add(Object::Stream(Stream::flate(s2_dict, b"q /PCPic1 Do Q\n")));

        let mut fonts = Dict::new();
        fonts.set(b"PCHelv".to_vec(), Object::Ref(font_ref));
        let mut xobjs = Dict::new();
        xobjs.set(b"PCPic1".to_vec(), Object::Ref(img_ref));
        let mut res = Dict::new();
        res.set(b"Font".to_vec(), Object::Dict(fonts));
        res.set(b"XObject".to_vec(), Object::Dict(xobjs));

        let pages_ref = doc.add(Dict::new());
        let mut page = Dict::new();
        page.set(b"Type".to_vec(), Object::name("Page"));
        page.set(b"Parent".to_vec(), Object::Ref(pages_ref));
        page.set(b"MediaBox".to_vec(), Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(612), Object::Int(792)]));
        page.set(b"Resources".to_vec(), Object::Dict(res));
        page.set(b"Contents".to_vec(), Object::Array(vec![Object::Ref(s1), Object::Ref(s2)]));
        page.set(b"Metadata".to_vec(), Object::Ref(xmp));
        page.set(b"PieceInfo".to_vec(), Object::Dict(Dict::new()));
        page.set(b"Thumb".to_vec(), Object::Ref(img_ref));
        let page_ref = doc.add(page);

        let mut pages_dict = Dict::new();
        pages_dict.set(b"Type".to_vec(), Object::name("Pages"));
        pages_dict.set(b"Kids".to_vec(), Object::Array(vec![Object::Ref(page_ref)]));
        pages_dict.set(b"Count".to_vec(), Object::Int(1));
        doc.set(pages_ref, Object::Dict(pages_dict));

        let mut cat = Dict::new();
        cat.set(b"Type".to_vec(), Object::name("Catalog"));
        cat.set(b"Pages".to_vec(), Object::Ref(pages_ref));
        cat.set(b"Metadata".to_vec(), Object::Ref(xmp));
        cat.set(b"PieceInfo".to_vec(), Object::Dict(Dict::new()));
        let root_ref = doc.add(cat);
        doc.trailer_mut().set(b"Root".to_vec(), Object::Ref(root_ref));

        let mut info = Dict::new();
        info.set(b"Author".to_vec(), PdfString::text("Alice"));
        info.set(b"Producer".to_vec(), PdfString::text("FerricPDF"));
        info.set(b"ModDate".to_vec(), PdfString::text("D:20261129120000Z"));
        let info_ref = doc.add(info);
        doc.trailer_mut().set(b"Info".to_vec(), Object::Ref(info_ref));
        doc
    }

    #[test]
    fn polish_strips_every_metadata_marker_exif_and_revision_trace() {
        let doc = make_dirty_pdf();
        let (polished, report, audit) = polish_and_write(&doc, &PolishOptions::default()).expect("polish succeeds");
        assert!(report.info_entries_removed >= 3);
        assert!(report.xmp_streams_removed >= 2);
        assert!(report.image_metadata_segments_removed == 3, "expected APP1+APP13+COM stripped: {report:?}");
        assert!(report.pages_consolidated == 1);
        assert!(report.resources_normalized >= 2);
        assert!(audit.passed, "audit failed: {audit:?}");
        assert_eq!(audit.eof_count, 1);
        assert_eq!(audit.info_keys, 0);
        assert_eq!(audit.xmp_streams, 0);
        assert_eq!(audit.piece_info_count, 0);
        assert_eq!(audit.thumbnails_remaining, 0);
        assert_eq!(audit.editor_markers, 0);
        assert_eq!(audit.image_metadata_segments, 0);
        assert_eq!(audit.multi_stream_pages, 0);
        assert!(!contains_bytes(&polished, b"SecretAuthor"));
        assert!(!contains_bytes(&polished, b"Alice"));
        assert!(!contains_bytes(&polished, b"PdfCraft"));
        assert!(!contains_bytes(&polished, b"FerricPDF"));
        assert!(!contains_bytes(&polished, b"Exif"));
    }

    #[test]
    fn jpeg_strip_preserves_jfif_icc_and_adobe_cmyk_markers() {
        let mut jpeg = Vec::new();
        jpeg.extend_from_slice(&[0xFF, 0xD8]);
        jpeg.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x07, b'J', b'F', b'I', b'F', 0]);
        jpeg.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x06, b'E', b'x', b'i', b'f']);
        // APP2 ICC_PROFILE\0 (kept)
        let icc = b"ICC_PROFILE\0\x01\x01";
        jpeg.extend_from_slice(&[0xFF, 0xE2]);
        jpeg.extend_from_slice(&((icc.len() + 2) as u16).to_be_bytes());
        jpeg.extend_from_slice(icc);
        // APP14 Adobe (kept)
        jpeg.extend_from_slice(&[0xFF, 0xEE, 0x00, 0x08, b'A', b'd', b'o', b'b', b'e', 0]);
        jpeg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x04, 0x01, 0x02, 0x55, 0xFF, 0xD9]);

        let (clean, removed) = strip_jpeg_metadata(&jpeg);
        assert_eq!(removed, 1);
        assert_eq!(count_jpeg_metadata_segments(&clean), 0);
        assert!(contains_bytes(&clean, b"ICC_PROFILE"));
        assert!(contains_bytes(&clean, b"Adobe"));
        assert!(!contains_bytes(&clean, b"Exif"));
    }
}
