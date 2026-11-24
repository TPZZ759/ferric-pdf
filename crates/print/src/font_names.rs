//! Embedded TrueType and OpenType font isolation for Windows print spooling.
//!
//! Subsetted embedded TrueType fonts renumber their glyph IDs (for example, space may be glyph 11
//! in an embedded Arial subset while installed Arial uses glyph 3). Windows' `Windows.Data.Pdf` ->
//! Direct2D -> XPS print path matches embedded fonts by name against installed system fonts and can
//! draw subset glyph IDs using the installed font's outlines, garbling printed text.
//!
//! [`isolate_embedded_fonts`] renames each readable embedded TrueType/OpenType program to a unique
//! `PdfCraftPrint<n>` name inside its sfnt `name` table and across referencing PDF font objects
//! (`/BaseFont`, `/FontName`, preserving any `ABCDEF+` subset prefix). Glyphs, cmaps, widths,
//! encodings, and `/ToUnicode` tables remain untouched. Programs that cannot be decoded or safely
//! rewritten retain their original names everywhere.

use std::collections::BTreeMap;
use std::sync::Arc;

use pdfcraft_cos::{Dict, Document, ObjRef, Object, SaveOptions, Stream, write_full};

use crate::PrintError;

/// Whether [`crate::spool::submit`] isolates embedded font names before spooling (Windows only).
pub const RENAME_FOR_SPOOLER: bool = cfg!(windows);

/// Maximum decoded size of a single font program (64 MiB).
const MAX_PROGRAM_BYTES: usize = 64 << 20;

/// Maximum total decoded bytes across all font programs in one print job (512 MiB).
const MAX_TOTAL_DECODED_BYTES: usize = 512 << 20;

/// Upper bound on sfnt table directory count to reject corrupted font headers.
const MAX_SFNT_TABLES: usize = 256;

/// OpenType `name` IDs that identify a font face/family to DirectWrite / GDI.
const IDENTITY_NAME_IDS: [u16; 9] = [1, 3, 4, 6, 16, 18, 20, 21, 25];

/// PDF font subtypes whose `/FontDescriptor` may carry an embedded sfnt program.
const SFNT_FONT_SUBTYPES: [&[u8]; 5] = [b"TrueType", b"Type1", b"MMType1", b"CIDFontType0", b"CIDFontType2"];

/// Shared decoding byte cap across all embedded programs in a single PDF.
pub(crate) struct DecodeBudget {
    remaining: usize,
}

impl DecodeBudget {
    pub(crate) fn new(limit: usize) -> Self {
        Self { remaining: limit }
    }

    fn decode_stream(&mut self, stream: &Stream, per_stream_cap: usize) -> Option<Vec<u8>> {
        let cap = self.remaining.min(per_stream_cap);
        if cap == 0 {
            return None;
        }
        let decoded = stream.decoded_within(cap).ok()?;
        self.remaining = self.remaining.saturating_sub(decoded.len());
        Some(decoded)
    }
}

struct ProgramInfo {
    renamed: String,
    is_truetype: bool,
}

#[derive(Default)]
struct FontCatalog {
    programs: BTreeMap<ObjRef, ProgramInfo>,
    fonts: BTreeMap<ObjRef, ObjRef>,
    descriptors: BTreeMap<ObjRef, ObjRef>,
    type0_indirect: BTreeMap<ObjRef, ObjRef>,
    type0_inline: BTreeMap<ObjRef, (Option<ObjRef>, ObjRef)>,
}

impl FontCatalog {
    fn register_font(&mut self, doc: &Document, font: &Dict) -> Option<ObjRef> {
        if !font.name(b"Subtype").is_some_and(|s| SFNT_FONT_SUBTYPES.contains(&s)) {
            return None;
        }
        let descriptor_obj = font.get(b"FontDescriptor")?;
        let descriptor = doc.dict(descriptor_obj)?;
        let (program_ref, is_truetype) = embedded_program(doc, &descriptor)?;
        let next_id = self.programs.len() + 1;
        self.programs.entry(program_ref).or_insert_with(|| ProgramInfo { renamed: format!("PdfCraftPrint{next_id}"), is_truetype });
        if let Object::Ref(desc_ref) = descriptor_obj {
            self.descriptors.insert(*desc_ref, program_ref);
        }
        Some(program_ref)
    }
}

/// Rename every readable embedded TrueType/OpenType program in `pdf` to a unique name so Windows
/// never substitutes an installed system font for an embedded subset.
///
/// Returns `Ok(None)` if no embedded TrueType/OpenType programs were rewritten.
pub fn isolate_embedded_fonts(pdf: &[u8]) -> Result<Option<Vec<u8>>, PrintError> {
    isolate_embedded_fonts_with_budget(pdf, &mut DecodeBudget::new(MAX_TOTAL_DECODED_BYTES))
}

/// Alias for [`isolate_embedded_fonts`].
pub fn distinct(pdf: &[u8]) -> Result<Option<Vec<u8>>, PrintError> {
    isolate_embedded_fonts(pdf)
}

pub(crate) fn isolate_embedded_fonts_with_budget(pdf: &[u8], budget: &mut DecodeBudget) -> Result<Option<Vec<u8>>, PrintError> {
    let mut doc = Document::open(Arc::new(pdf.to_vec()))?;
    let mut catalog = collect_fonts(&doc);

    // Only rename PDF font dictionaries whose embedded sfnt binary was actually rewritten.
    catalog.programs.retain(|program_ref, info| rewrite_program_stream(&mut doc, *program_ref, info, budget));
    if catalog.programs.is_empty() {
        return Ok(None);
    }

    for (desc_ref, prog_ref) in &catalog.descriptors {
        let Some(info) = catalog.programs.get(prog_ref) else { continue };
        doc.update_dict(*desc_ref, |d| set_renamed_key(d, b"FontName", &info.renamed))?;
    }
    for (font_ref, prog_ref) in &catalog.fonts {
        let Some(info) = catalog.programs.get(prog_ref) else { continue };
        doc.update_dict(*font_ref, |d| rename_font_dict(d, &info.renamed))?;
    }
    for (type0_ref, cid_ref) in &catalog.type0_indirect {
        let Some(info) = catalog.fonts.get(cid_ref).and_then(|p| catalog.programs.get(p)) else { continue };
        doc.update_dict(*type0_ref, |d| set_renamed_key(d, b"BaseFont", &info.renamed))?;
    }
    for (type0_ref, (array_ref, prog_ref)) in &catalog.type0_inline {
        let Some(info) = catalog.programs.get(prog_ref) else { continue };
        doc.update_dict(*type0_ref, |d| {
            set_renamed_key(d, b"BaseFont", &info.renamed);
            if let Some(Object::Array(descendants)) = d.get_mut(b"DescendantFonts") {
                rename_first_inline_cid(descendants, &info.renamed);
            }
        })?;
        if let Some(arr_ref) = array_ref {
            let Object::Array(mut descendants) = doc.get(*arr_ref).as_ref().clone() else { continue };
            rename_first_inline_cid(&mut descendants, &info.renamed);
            doc.set(*arr_ref, Object::Array(descendants));
        }
    }

    Ok(Some(write_full(&doc, &SaveOptions::default())?))
}

fn collect_fonts(doc: &Document) -> FontCatalog {
    let mut catalog = FontCatalog::default();
    for (obj_ref, obj) in doc.scan_objects() {
        let Object::Dict(dict) = obj.as_ref() else { continue };
        if dict.name(b"Subtype") == Some(b"Type0") {
            register_type0(doc, obj_ref, dict, &mut catalog);
        } else if let Some(prog_ref) = catalog.register_font(doc, dict) {
            catalog.fonts.insert(obj_ref, prog_ref);
        }
    }
    catalog
}

fn register_type0(doc: &Document, type0_ref: ObjRef, dict: &Dict, catalog: &mut FontCatalog) {
    let Some(descendants_obj) = dict.get(b"DescendantFonts") else { return };
    let indirect_array = match descendants_obj {
        Object::Ref(r) => Some(*r),
        _ => None,
    };
    let resolved = doc.resolve(descendants_obj);
    match resolved.as_array().and_then(|a| a.first()) {
        Some(Object::Ref(cid_ref)) => {
            catalog.type0_indirect.insert(type0_ref, *cid_ref);
        }
        Some(Object::Dict(inline_cid)) => {
            if let Some(prog_ref) = catalog.register_font(doc, inline_cid) {
                catalog.type0_inline.insert(type0_ref, (indirect_array, prog_ref));
            }
        }
        _ => {}
    }
}

fn rename_font_dict(dict: &mut Dict, name: &str) {
    set_renamed_key(dict, b"BaseFont", name);
    if let Some(Object::Dict(inline_desc)) = dict.get_mut(b"FontDescriptor") {
        set_renamed_key(inline_desc, b"FontName", name);
    }
}

fn rename_first_inline_cid(descendants: &mut [Object], name: &str) {
    if let Some(Object::Dict(cid)) = descendants.first_mut() {
        rename_font_dict(cid, name);
    }
}

fn embedded_program(doc: &Document, descriptor: &Dict) -> Option<(ObjRef, bool)> {
    if let Some(Object::Ref(prog)) = descriptor.get(b"FontFile2") {
        return Some((*prog, true));
    }
    let Some(Object::Ref(prog)) = descriptor.get(b"FontFile3") else { return None };
    let is_opentype = matches!(doc.get(*prog).as_ref(), Object::Stream(s) if s.dict.name(b"Subtype") == Some(b"OpenType"));
    is_opentype.then_some((*prog, false))
}

fn subset_prefix(name: &[u8]) -> Option<&[u8]> {
    let tag = name.get(..7)?;
    let (letters, plus) = tag.split_at(6);
    (letters.iter().all(u8::is_ascii_uppercase) && plus == b"+").then_some(tag)
}

fn set_renamed_key(dict: &mut Dict, key: &[u8], new_name: &str) {
    let mut bytes = dict.name(key).and_then(subset_prefix).map(<[u8]>::to_vec).unwrap_or_default();
    bytes.extend_from_slice(new_name.as_bytes());
    dict.set(key.to_vec(), Object::Name(bytes));
}

fn rewrite_program_stream(doc: &mut Document, prog_ref: ObjRef, info: &ProgramInfo, budget: &mut DecodeBudget) -> bool {
    let obj = doc.get(prog_ref);
    let Object::Stream(stream) = obj.as_ref() else { return false };
    let Some(raw_sfnt) = budget.decode_stream(stream, MAX_PROGRAM_BYTES) else { return false };
    let Some(rewritten) = rename_sfnt_name_table(&raw_sfnt, &info.renamed) else { return false };
    let mut dict = stream.dict.clone();
    dict.remove(b"DL");
    dict.remove(b"Length");
    if info.is_truetype || dict.contains(b"Length1") {
        dict.set(b"Length1".to_vec(), Object::Int(i64::try_from(rewritten.len()).unwrap_or(i64::MAX)));
    }
    doc.set(prog_ref, Object::Stream(Stream::flate(dict, &rewritten)));
    true
}

fn read_u16_be(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

fn read_u32_be(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn sfnt_checksum(data: &[u8]) -> u32 {
    data.chunks(4).fold(0_u32, |acc, chunk| {
        let mut word = [0_u8; 4];
        for (dst, src) in word.iter_mut().zip(chunk) {
            *dst = *src;
        }
        acc.wrapping_add(u32::from_be_bytes(word))
    })
}

/// Rewrite the `name` table identity records of a single sfnt (TrueType or CFF OpenType) font
/// binary to `new_name`, updating the table directory entry and `head` checksum adjustment.
///
/// Returns `None` for non-sfnt data, font collections (`ttcf`), corrupted tables, or overflows.
pub(crate) fn rename_sfnt_name_table(program: &[u8], new_name: &str) -> Option<Vec<u8>> {
    let sfnt_version = program.get(..4)?;
    if sfnt_version != [0, 1, 0, 0] && sfnt_version != b"true" && sfnt_version != b"OTTO" {
        return None;
    }
    let num_tables = usize::from(read_u16_be(program, 4)?);
    if num_tables == 0 || num_tables > MAX_SFNT_TABLES {
        return None;
    }

    let mut name_entry: Option<usize> = None;
    let mut head_offset: Option<usize> = None;
    for idx in 0..num_tables {
        let entry = 12_usize.checked_add(idx.checked_mul(16)?)?;
        let tag = program.get(entry..entry.checked_add(4)?)?;
        if tag == b"name" {
            name_entry = Some(entry);
        } else if tag == b"head" {
            head_offset = Some(usize::try_from(read_u32_be(program, entry + 8)?).ok()?);
        }
    }

    let name_entry = name_entry?;
    let name_offset = usize::try_from(read_u32_be(program, name_entry + 8)?).ok()?;
    let name_len = usize::try_from(read_u32_be(program, name_entry + 12)?).ok()?;
    let old_name_table = program.get(name_offset..name_offset.checked_add(name_len)?)?;
    let new_name_table = rewrite_name_table(old_name_table, new_name)?;

    let mut out = program.to_vec();
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    let new_offset = u32::try_from(out.len()).ok()?;
    let new_len = u32::try_from(new_name_table.len()).ok()?;
    let new_sum = sfnt_checksum(&new_name_table);

    out.get_mut(name_entry + 4..name_entry + 8)?.copy_from_slice(&new_sum.to_be_bytes());
    out.get_mut(name_entry + 8..name_entry + 12)?.copy_from_slice(&new_offset.to_be_bytes());
    out.get_mut(name_entry + 12..name_entry + 16)?.copy_from_slice(&new_len.to_be_bytes());
    out.extend_from_slice(&new_name_table);

    if let Some(head) = head_offset {
        let adj_range = head.checked_add(8)?..head.checked_add(12)?;
        out.get_mut(adj_range.clone())?.fill(0);
        let full_sum = sfnt_checksum(&out);
        let adjustment = 0xb1b0_afba_u32.wrapping_sub(full_sum);
        out.get_mut(adj_range)?.copy_from_slice(&adjustment.to_be_bytes());
    }
    Some(out)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum StringSource {
    Original(u16, u16),
    Utf16Be,
    AsciiBytes,
}

fn identity_encoding(platform: u16, encoding: u16) -> Option<StringSource> {
    match (platform, encoding) {
        (0, _) | (3, 0 | 1 | 10) => Some(StringSource::Utf16Be),
        (1, _) => Some(StringSource::AsciiBytes),
        _ => None,
    }
}

fn rewrite_name_table(table: &[u8], new_name: &str) -> Option<Vec<u8>> {
    let format = read_u16_be(table, 0)?;
    if format > 1 {
        return None;
    }
    let count = usize::from(read_u16_be(table, 2)?);
    let string_offset = usize::from(read_u16_be(table, 4)?);
    let slice_old = |off: u16, len: u16| table.get(string_offset.checked_add(usize::from(off))?..)?.get(..usize::from(len));

    let records_end = 6_usize.checked_add(count.checked_mul(12)?)?;
    let lang_tag_count = if format == 1 { usize::from(read_u16_be(table, records_end)?) } else { 0 };
    let header_end = records_end.checked_add(if format == 1 { 2_usize.checked_add(lang_tag_count.checked_mul(4)?)? } else { 0 })?;
    // Refuse tables whose declared record/tag headers overlap the string storage or exceed u16 offsets.
    u16::try_from(header_end).ok()?;
    if header_end > string_offset || string_offset > table.len() {
        return None;
    }

    let mut kept_records: Vec<([u16; 4], StringSource)> = Vec::with_capacity(count);
    for idx in 0..count {
        let base = 6 + idx * 12;
        let platform = read_u16_be(table, base)?;
        let encoding = read_u16_be(table, base + 2)?;
        let language = read_u16_be(table, base + 4)?;
        let name_id = read_u16_be(table, base + 6)?;
        let source = if IDENTITY_NAME_IDS.contains(&name_id) {
            identity_encoding(platform, encoding)
        } else {
            let length = read_u16_be(table, base + 8)?;
            let offset = read_u16_be(table, base + 10)?;
            slice_old(offset, length).map(|_| StringSource::Original(offset, length))
        };
        if let Some(src) = source {
            kept_records.push(([platform, encoding, language, name_id], src));
        }
    }

    let mut lang_tags = Vec::with_capacity(lang_tag_count);
    for idx in 0..lang_tag_count {
        let base = records_end + 2 + idx * 4;
        let length = read_u16_be(table, base)?;
        let offset = read_u16_be(table, base + 2)?;
        slice_old(offset, length)?;
        lang_tags.push(StringSource::Original(offset, length));
    }

    let utf16_name: Vec<u8> = new_name.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let mut placed: BTreeMap<StringSource, [u16; 2]> = BTreeMap::new();
    let mut storage = Vec::new();
    let mut intern = |src: StringSource| -> Option<[u16; 2]> {
        if let Some(existing) = placed.get(&src) {
            return Some(*existing);
        }
        let bytes: &[u8] = match src {
            StringSource::Original(off, len) => slice_old(off, len)?,
            StringSource::Utf16Be => &utf16_name,
            StringSource::AsciiBytes => new_name.as_bytes(),
        };
        let entry = [u16::try_from(bytes.len()).ok()?, u16::try_from(storage.len()).ok()?];
        storage.extend_from_slice(bytes);
        placed.insert(src, entry);
        Some(entry)
    };

    let new_header_len = 6 + kept_records.len() * 12 + if format == 1 { 2 + lang_tags.len() * 4 } else { 0 };
    let new_count_u16 = u16::try_from(kept_records.len()).ok()?;
    let new_storage_off = u16::try_from(new_header_len).ok()?;

    let mut out = Vec::with_capacity(new_header_len);
    for v in [format, new_count_u16, new_storage_off] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    for (key, src) in &kept_records {
        let [len, off] = intern(*src)?;
        for v in [key[0], key[1], key[2], key[3], len, off] {
            out.extend_from_slice(&v.to_be_bytes());
        }
    }
    if format == 1 {
        out.extend_from_slice(&u16::try_from(lang_tags.len()).ok()?.to_be_bytes());
        for tag in &lang_tags {
            let [len, off] = intern(*tag)?;
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(&off.to_be_bytes());
        }
    }
    out.extend_from_slice(&storage);
    Some(out)
}
