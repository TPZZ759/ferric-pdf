//! Export a PDF ▸ PowerPoint, and Word with the exact layout: each page keeps its look. A page is
//! a picture of everything but its upright text (vector art, images, rotated watermarks) with
//! the text over it in editable boxes at its own positions, fonts, sizes and colours. Boxes
//! neither wrap nor pad, and keep each line as the PDF broke it, so nothing reflows.

use crate::{Image, Zip, esc, hex};

/// One line of a text box: its text (logical order) and its box in user space (y up).
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutLine {
    pub text: String,
    pub rect: [f64; 4],
}

/// How a box's lines are aligned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// A paragraph placed on its page.
#[derive(Clone, Debug, PartialEq)]
pub struct TextBox {
    pub lines: Vec<LayoutLine>,
    /// [x0, y0, x1, y1] in user space (y up).
    pub rect: [f64; 4],
    /// Font size in points.
    pub size: f64,
    pub bold: bool,
    pub italic: bool,
    pub color: [f64; 3],
    /// The font family to name ("Calibri").
    pub font: String,
    /// Right to left (Arabic, Hebrew).
    pub rtl: bool,
    /// Set vertically, top to bottom.
    pub vertical: bool,
}

impl TextBox {
    /// The alignment the lines share: the edge (or centre) along which they line up.
    pub fn align(&self) -> Align {
        if self.lines.len() < 2 {
            return if self.rtl { Align::Right } else { Align::Left };
        }
        let spread = |f: &dyn Fn(&[f64; 4]) -> f64| {
            let v: Vec<f64> = self.lines.iter().map(|l| f(&l.rect)).collect();
            v.iter().copied().fold(f64::MIN, f64::max) - v.iter().copied().fold(f64::MAX, f64::min)
        };
        let tol = self.size.max(1.0) * 0.5;
        let (left, right, centre) = (spread(&|r| r[0]), spread(&|r| r[2]), spread(&|r| (r[0] + r[2]) / 2.0));
        if self.rtl && right <= tol {
            Align::Right
        } else if left <= tol {
            Align::Left
        } else if right <= tol {
            Align::Right
        } else if centre <= tol {
            Align::Center
        } else if self.rtl {
            Align::Right
        } else {
            Align::Left
        }
    }

    /// The distance between baselines, in points (the size × 1.2 for one line).
    fn line_pitch(&self) -> f64 {
        let bottoms: Vec<f64> = self.lines.iter().map(|l| l.rect[1]).collect();
        let gaps: Vec<f64> = bottoms.windows(2).map(|w| w[0] - w[1]).filter(|g| *g > 0.0).collect();
        if gaps.is_empty() { self.size * 1.2 } else { gaps.iter().sum::<f64>() / gaps.len() as f64 }
    }
}

/// A page laid out: its size in points, the picture behind the text, and the text boxes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayoutPage {
    pub width: f64,
    pub height: f64,
    pub background: Option<Image>,
    pub boxes: Vec<TextBox>,
}

/// Points → EMU (English Metric Units, 12 700 a point), never negative.
fn emu(pt: f64) -> i64 {
    if pt.is_finite() { (pt * 12700.0).round().clamp(0.0, 1e12) as i64 } else { 0 }
}

/// A text box's position and size in EMU from the top-left of the page: (x, y, cx, cy).
fn place(b: &TextBox, page_h: f64) -> (i64, i64, i64, i64) {
    let [x0, y0, x1, y1] = b.rect;
    let pad = b.size.max(1.0) * 0.1;
    // A touch wider than the text: the box never wraps, but a face a little wider still fits.
    let w = (x1 - x0) * 1.04 + pad;
    let h = (y1 - y0) + pad;
    (emu(x0.min(x1) - if b.rtl { w - (x1 - x0) } else { 0.0 }), emu(page_h - y1.max(y0)), emu(w), emu(h))
}

/// Text fit for XML; a box's lines in logical order.
fn line_text(l: &LayoutLine) -> String {
    esc(l.text.trim_end())
}

// ---- PowerPoint -------------------------------------------------------------------------

const PML: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
const DML: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const PKG_REL: &str = "http://schemas.openxmlformats.org/package/2006/relationships";

/// A minimal theme: Office's colours, Calibri, plain fills and lines (PowerPoint requires the
/// three lists of each kind of style).
fn theme() -> String {
    let fill = "<a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill>";
    let line = "<a:ln w=\"9525\"><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill></a:ln>";
    let effect = "<a:effectStyle><a:effectLst/></a:effectStyle>";
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<a:theme xmlns:a=\"{DML}\" name=\"Office\"><a:themeElements>\
<a:clrScheme name=\"Office\"><a:dk1><a:srgbClr val=\"000000\"/></a:dk1><a:lt1><a:srgbClr val=\"FFFFFF\"/></a:lt1><a:dk2><a:srgbClr val=\"44546A\"/></a:dk2><a:lt2><a:srgbClr val=\"E7E6E6\"/></a:lt2>\
<a:accent1><a:srgbClr val=\"4472C4\"/></a:accent1><a:accent2><a:srgbClr val=\"ED7D31\"/></a:accent2><a:accent3><a:srgbClr val=\"A5A5A5\"/></a:accent3><a:accent4><a:srgbClr val=\"FFC000\"/></a:accent4>\
<a:accent5><a:srgbClr val=\"5B9BD5\"/></a:accent5><a:accent6><a:srgbClr val=\"70AD47\"/></a:accent6><a:hlink><a:srgbClr val=\"0563C1\"/></a:hlink><a:folHlink><a:srgbClr val=\"954F72\"/></a:folHlink></a:clrScheme>\
<a:fontScheme name=\"Office\"><a:majorFont><a:latin typeface=\"Calibri\"/><a:ea typeface=\"\"/><a:cs typeface=\"\"/></a:majorFont><a:minorFont><a:latin typeface=\"Calibri\"/><a:ea typeface=\"\"/><a:cs typeface=\"\"/></a:minorFont></a:fontScheme>\
<a:fmtScheme name=\"Office\"><a:fillStyleLst>{fill}{fill}{fill}</a:fillStyleLst><a:lnStyleLst>{line}{line}{line}</a:lnStyleLst>\
<a:effectStyleLst>{effect}{effect}{effect}</a:effectStyleLst><a:bgFillStyleLst>{fill}{fill}{fill}</a:bgFillStyleLst></a:fmtScheme>\
</a:themeElements></a:theme>"
    )
}

/// The run properties of a box's text in DrawingML (sizes in hundredths of a point).
fn dml_run(b: &TextBox) -> String {
    let sz = if b.size.is_finite() { (b.size * 100.0).round().clamp(100.0, 400_000.0) as i64 } else { 1200 };
    let colour = hex(b.color).unwrap_or_else(|| "000000".into());
    let face = esc(&b.font);
    format!(
        "<a:rPr lang=\"en-US\" sz=\"{sz}\" b=\"{}\" i=\"{}\" dirty=\"0\"><a:solidFill><a:srgbClr val=\"{colour}\"/></a:solidFill>\
<a:latin typeface=\"{face}\"/><a:ea typeface=\"{face}\"/><a:cs typeface=\"{face}\"/></a:rPr>",
        u8::from(b.bold),
        u8::from(b.italic)
    )
}

fn slide_box(b: &TextBox, id: usize, page_h: f64) -> String {
    let (x, y, cx, cy) = place(b, page_h);
    let algn = match b.align() {
        Align::Left => "l",
        Align::Center => "ctr",
        Align::Right => "r",
    };
    let pitch = (b.line_pitch() * 100.0).round().clamp(0.0, 158_400.0) as i64;
    let vert = if b.vertical { " vert=\"eaVert\"" } else { "" };
    let rpr = dml_run(b);
    let mut paras = String::new();
    for l in &b.lines {
        paras.push_str(&format!(
            "<a:p><a:pPr algn=\"{algn}\"{}><a:lnSpc><a:spcPts val=\"{pitch}\"/></a:lnSpc><a:spcBef><a:spcPts val=\"0\"/></a:spcBef><a:spcAft><a:spcPts val=\"0\"/></a:spcAft></a:pPr>\
<a:r>{rpr}<a:t>{}</a:t></a:r></a:p>",
            if b.rtl { " rtl=\"1\"" } else { "" },
            line_text(l)
        ));
    }
    format!(
        "<p:sp><p:nvSpPr><p:cNvPr id=\"{id}\" name=\"Text {id}\"/><p:cNvSpPr txBox=\"1\"/><p:nvPr/></p:nvSpPr>\
<p:spPr><a:xfrm><a:off x=\"{x}\" y=\"{y}\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom><a:noFill/></p:spPr>\
<p:txBody><a:bodyPr wrap=\"none\" lIns=\"0\" tIns=\"0\" rIns=\"0\" bIns=\"0\" anchor=\"t\"{vert}><a:noAutofit/></a:bodyPr><a:lstStyle/>{paras}</p:txBody></p:sp>"
    )
}

/// PowerPoint's slide size limits: 1 to 56 inches.
fn slide_emu(pt: f64) -> i64 {
    emu(pt).clamp(914_400, 51_206_400)
}

/// A PowerPoint presentation (.pptx): one slide per page, the size of the first page, each slide
/// its page's picture with the text in editable boxes over it.
pub fn pptx_layout(pages: &[LayoutPage], title: &str) -> Vec<u8> {
    let (sw, sh) = pages.first().map_or((9_144_000, 6_858_000), |p| (slide_emu(p.width), slide_emu(p.height)));
    let mut z = Zip::default();
    let mut types = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/>\
<Default Extension=\"png\" ContentType=\"image/png\"/><Default Extension=\"jpg\" ContentType=\"image/jpeg\"/>\
<Override PartName=\"/ppt/presentation.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml\"/>\
<Override PartName=\"/ppt/slideMasters/slideMaster1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml\"/>\
<Override PartName=\"/ppt/slideLayouts/slideLayout1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml\"/>\
<Override PartName=\"/ppt/theme/theme1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.theme+xml\"/>\
<Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/>",
    );
    let mut pres_rels = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"{PKG_REL}\">\
<Relationship Id=\"rId1\" Type=\"{REL}/slideMaster\" Target=\"slideMasters/slideMaster1.xml\"/>\
<Relationship Id=\"rIdTheme\" Type=\"{REL}/theme\" Target=\"theme/theme1.xml\"/>"
    );
    let mut ids = String::new();
    let tree_start = "<p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr>";
    for (i, page) in pages.iter().enumerate() {
        let n = i + 1;
        // Every slide has the first page's size; a page of another size is scaled to fit.
        let k = if page.width > 0.0 && page.height > 0.0 {
            (sw as f64 / emu(page.width).max(1) as f64).min(sh as f64 / emu(page.height).max(1) as f64)
        } else {
            1.0
        };
        let mut tree = String::from(tree_start);
        let mut rels = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"{PKG_REL}\">\
<Relationship Id=\"rId1\" Type=\"{REL}/slideLayout\" Target=\"../slideLayouts/slideLayout1.xml\"/>"
        );
        let mut id = 2;
        if let Some(bg) = &page.background {
            let name = format!("page{n}.{}", bg.ext);
            z.add(&format!("ppt/media/{name}"), &bg.bytes, false);
            rels.push_str(&format!("<Relationship Id=\"rIdBg\" Type=\"{REL}/image\" Target=\"../media/{name}\"/>"));
            let (cx, cy) = ((emu(page.width) as f64 * k) as i64, (emu(page.height) as f64 * k) as i64);
            tree.push_str(&format!(
                "<p:pic><p:nvPicPr><p:cNvPr id=\"{id}\" name=\"Page {n}\"/><p:cNvPicPr><a:picLocks noGrp=\"1\"/></p:cNvPicPr><p:nvPr/></p:nvPicPr>\
<p:blipFill><a:blip r:embed=\"rIdBg\"/><a:stretch><a:fillRect/></a:stretch></p:blipFill>\
<p:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr></p:pic>"
            ));
            id += 1;
        }
        for b in &page.boxes {
            let mut scaled = b.clone();
            if (k - 1.0).abs() > 1e-6 {
                scaled.rect = b.rect.map(|v| v * k);
                scaled.size = b.size * k;
                for l in &mut scaled.lines {
                    l.rect = l.rect.map(|v| v * k);
                }
            }
            tree.push_str(&slide_box(&scaled, id, page.height * k));
            id += 1;
        }
        rels.push_str("</Relationships>");
        let slide = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:sld xmlns:a=\"{DML}\" xmlns:r=\"{REL}\" xmlns:p=\"{PML}\"><p:cSld><p:spTree>{tree}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"
        );
        z.add(&format!("ppt/slides/slide{n}.xml"), slide.as_bytes(), true);
        z.add(&format!("ppt/slides/_rels/slide{n}.xml.rels"), rels.as_bytes(), true);
        types.push_str(&format!(
            "<Override PartName=\"/ppt/slides/slide{n}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slide+xml\"/>"
        ));
        pres_rels.push_str(&format!("<Relationship Id=\"rIdS{n}\" Type=\"{REL}/slide\" Target=\"slides/slide{n}.xml\"/>"));
        ids.push_str(&format!("<p:sldId id=\"{}\" r:id=\"rIdS{n}\"/>", 255 + n));
    }
    types.push_str("</Types>");
    pres_rels.push_str("</Relationships>");
    let presentation = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:presentation xmlns:a=\"{DML}\" xmlns:r=\"{REL}\" xmlns:p=\"{PML}\" saveSubsetFonts=\"1\">\
<p:sldMasterIdLst><p:sldMasterId id=\"2147483648\" r:id=\"rId1\"/></p:sldMasterIdLst><p:sldIdLst>{ids}</p:sldIdLst>\
<p:sldSz cx=\"{sw}\" cy=\"{sh}\"/><p:notesSz cx=\"6858000\" cy=\"9144000\"/><p:defaultTextStyle/></p:presentation>"
    );
    let master = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:sldMaster xmlns:a=\"{DML}\" xmlns:r=\"{REL}\" xmlns:p=\"{PML}\"><p:cSld><p:bg><p:bgRef idx=\"1001\"><a:schemeClr val=\"bg1\"/></p:bgRef></p:bg><p:spTree>{tree_start}</p:spTree></p:cSld>\
<p:clrMap bg1=\"lt1\" tx1=\"dk1\" bg2=\"lt2\" tx2=\"dk2\" accent1=\"accent1\" accent2=\"accent2\" accent3=\"accent3\" accent4=\"accent4\" accent5=\"accent5\" accent6=\"accent6\" hlink=\"hlink\" folHlink=\"folHlink\"/>\
<p:sldLayoutIdLst><p:sldLayoutId id=\"2147483649\" r:id=\"rId1\"/></p:sldLayoutIdLst></p:sldMaster>"
    );
    let master_rels = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"{PKG_REL}\">\
<Relationship Id=\"rId1\" Type=\"{REL}/slideLayout\" Target=\"../slideLayouts/slideLayout1.xml\"/><Relationship Id=\"rId2\" Type=\"{REL}/theme\" Target=\"../theme/theme1.xml\"/></Relationships>"
    );
    let layout = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:sldLayout xmlns:a=\"{DML}\" xmlns:r=\"{REL}\" xmlns:p=\"{PML}\" type=\"blank\" preserve=\"1\"><p:cSld name=\"Blank\"><p:spTree>{tree_start}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>"
    );
    let layout_rels = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"{PKG_REL}\"><Relationship Id=\"rId1\" Type=\"{REL}/slideMaster\" Target=\"../slideMasters/slideMaster1.xml\"/></Relationships>"
    );
    let rels = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"{PKG_REL}\">\
<Relationship Id=\"rId1\" Type=\"{REL}/officeDocument\" Target=\"ppt/presentation.xml\"/>\
<Relationship Id=\"rId2\" Type=\"{PKG_REL}/metadata/core-properties\" Target=\"docProps/core.xml\"/></Relationships>"
    );
    z.add("[Content_Types].xml", types.as_bytes(), true);
    z.add("_rels/.rels", rels.as_bytes(), true);
    z.add("docProps/core.xml", crate::core_xml(title).as_bytes(), true);
    z.add("ppt/presentation.xml", presentation.as_bytes(), true);
    z.add("ppt/_rels/presentation.xml.rels", pres_rels.as_bytes(), true);
    z.add("ppt/slideMasters/slideMaster1.xml", master.as_bytes(), true);
    z.add("ppt/slideMasters/_rels/slideMaster1.xml.rels", master_rels.as_bytes(), true);
    z.add("ppt/slideLayouts/slideLayout1.xml", layout.as_bytes(), true);
    z.add("ppt/slideLayouts/_rels/slideLayout1.xml.rels", layout_rels.as_bytes(), true);
    z.add("ppt/theme/theme1.xml", theme().as_bytes(), true);
    z.finish()
}

// ---- Word, exact layout -----------------------------------------------------------------

/// Points → twips (twentieths of a point), within Word's page size limits.
fn twips(pt: f64) -> i64 {
    if pt.is_finite() { (pt * 20.0).round().clamp(144.0, 31680.0) as i64 } else { 12240 }
}

/// A run of a box's text in WordprocessingML.
fn w_run(b: &TextBox, text: &str) -> String {
    let face = esc(&b.font);
    let mut rpr = format!("<w:rFonts w:ascii=\"{face}\" w:hAnsi=\"{face}\" w:eastAsia=\"{face}\" w:cs=\"{face}\"/>");
    if b.bold {
        rpr.push_str("<w:b/><w:bCs/>");
    }
    if b.italic {
        rpr.push_str("<w:i/><w:iCs/>");
    }
    if let Some(h) = hex(b.color) {
        rpr.push_str(&format!("<w:color w:val=\"{h}\"/>"));
    }
    let half = if b.size.is_finite() { (b.size * 2.0).round().clamp(2.0, 3276.0) as i64 } else { 24 };
    rpr.push_str(&format!("<w:sz w:val=\"{half}\"/><w:szCs w:val=\"{half}\"/>"));
    if b.rtl {
        rpr.push_str("<w:rtl/>");
    }
    format!("<w:r><w:rPr>{rpr}</w:rPr><w:t xml:space=\"preserve\">{text}</w:t></w:r>")
}

/// An anchored drawing placed on the page at (x, y) EMU, `cx` × `cy`, in front of or behind text.
fn anchor(id: usize, x: i64, y: i64, cx: i64, cy: i64, behind: bool, graphic: &str) -> String {
    format!(
        "<w:r><w:drawing><wp:anchor distT=\"0\" distB=\"0\" distL=\"0\" distR=\"0\" simplePos=\"0\" relativeHeight=\"{}\" behindDoc=\"{}\" locked=\"0\" layoutInCell=\"1\" allowOverlap=\"1\">\
<wp:simplePos x=\"0\" y=\"0\"/><wp:positionH relativeFrom=\"page\"><wp:posOffset>{x}</wp:posOffset></wp:positionH><wp:positionV relativeFrom=\"page\"><wp:posOffset>{y}</wp:posOffset></wp:positionV>\
<wp:extent cx=\"{cx}\" cy=\"{cy}\"/><wp:effectExtent l=\"0\" t=\"0\" r=\"0\" b=\"0\"/><wp:wrapNone/><wp:docPr id=\"{id}\" name=\"Shape {id}\"/><wp:cNvGraphicFramePr/>\
<a:graphic xmlns:a=\"{DML}\">{graphic}</a:graphic></wp:anchor></w:drawing></w:r>",
        id + 1,
        u8::from(behind)
    )
}

fn word_box(b: &TextBox, id: usize, page_h: f64) -> String {
    let (x, y, cx, cy) = place(b, page_h);
    let jc = match b.align() {
        Align::Left => "left",
        Align::Center => "center",
        Align::Right => "right",
    };
    let line = (b.line_pitch() * 20.0).round().clamp(20.0, 31680.0) as i64;
    let mut paras = String::new();
    for l in &b.lines {
        paras.push_str(&format!(
            "<w:p><w:pPr>{}<w:spacing w:before=\"0\" w:after=\"0\" w:line=\"{line}\" w:lineRule=\"exact\"/><w:jc w:val=\"{jc}\"/></w:pPr>{}</w:p>",
            if b.rtl { "<w:bidi/>" } else { "" },
            w_run(b, &line_text(l))
        ));
    }
    let vert = if b.vertical { "eaVert" } else { "horz" };
    let graphic = format!(
        "<a:graphicData uri=\"http://schemas.microsoft.com/office/word/2010/wordprocessingShape\"><wps:wsp><wps:cNvSpPr txBox=\"1\"/>\
<wps:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom><a:noFill/><a:ln><a:noFill/></a:ln></wps:spPr>\
<wps:txbx><w:txbxContent>{paras}</w:txbxContent></wps:txbx>\
<wps:bodyPr rot=\"0\" vert=\"{vert}\" wrap=\"none\" lIns=\"0\" tIns=\"0\" rIns=\"0\" bIns=\"0\" anchor=\"t\" anchorCtr=\"0\"><a:noAutofit/></wps:bodyPr></wps:wsp></a:graphicData>"
    );
    anchor(id, x, y, cx, cy, false, &graphic)
}

/// A Word document (.docx) that keeps each page's layout: a section per page at its size with no
/// margins, its picture anchored behind the text, its paragraphs in text boxes anchored at their
/// positions. Nothing flows, so a page never spills onto a second one.
pub fn docx_layout(pages: &[LayoutPage], title: &str) -> Vec<u8> {
    let mut body = String::new();
    let mut media: Vec<(String, &Image)> = Vec::new();
    let mut id = 1;
    let sect = |p: &LayoutPage| {
        format!(
            "<w:sectPr><w:pgSz w:w=\"{}\" w:h=\"{}\"/><w:pgMar w:top=\"0\" w:right=\"0\" w:bottom=\"0\" w:left=\"0\" w:header=\"0\" w:footer=\"0\" w:gutter=\"0\"/></w:sectPr>",
            twips(p.width),
            twips(p.height)
        )
    };
    for (i, page) in pages.iter().enumerate() {
        let mut runs = String::new();
        if let Some(bg) = &page.background {
            let n = media.len() + 1;
            let name = format!("page{n}.{}", bg.ext);
            let (cx, cy) = (emu(page.width), emu(page.height));
            let graphic = format!(
                "<a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/picture\"><pic:pic xmlns:pic=\"http://schemas.openxmlformats.org/drawingml/2006/picture\">\
<pic:nvPicPr><pic:cNvPr id=\"{id}\" name=\"{name}\"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed=\"rIdImg{n}\"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>\
<pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData>"
            );
            runs.push_str(&anchor(id, 0, 0, cx, cy, true, &graphic));
            media.push((name, bg));
            id += 1;
        }
        for b in &page.boxes {
            runs.push_str(&word_box(b, id, page.height));
            id += 1;
        }
        // The page's one paragraph holds its drawings; it ends the page's section (the last
        // section is the body's own).
        let ppr = if i + 1 < pages.len() {
            format!("<w:pPr><w:spacing w:before=\"0\" w:after=\"0\" w:line=\"20\" w:lineRule=\"exact\"/>{}</w:pPr>", sect(page))
        } else {
            "<w:pPr><w:spacing w:before=\"0\" w:after=\"0\" w:line=\"20\" w:lineRule=\"exact\"/></w:pPr>".to_string()
        };
        body.push_str(&format!("<w:p>{ppr}{runs}</w:p>"));
    }
    let last = pages.last().map_or_else(|| sect(&LayoutPage { width: 612.0, height: 792.0, ..Default::default() }), sect);
    let doc = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" xmlns:r=\"{REL}\" \
xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\" xmlns:a=\"{DML}\" \
xmlns:wps=\"http://schemas.microsoft.com/office/word/2010/wordprocessingShape\"><w:body>{body}{last}</w:body></w:document>"
    );
    crate::docx_package(&doc, &media, title)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tb(lines: &[(&str, [f64; 4])], rtl: bool) -> TextBox {
        TextBox {
            lines: lines.iter().map(|(t, r)| LayoutLine { text: (*t).into(), rect: *r }).collect(),
            rect: [72.0, 600.0, 300.0, 700.0],
            size: 12.0,
            bold: true,
            italic: false,
            color: [1.0, 0.0, 0.0],
            font: "Calibri".into(),
            rtl,
            vertical: false,
        }
    }

    #[test]
    fn boxes_know_how_their_lines_line_up() {
        let left = tb(&[("a", [72.0, 690.0, 200.0, 700.0]), ("bb", [72.0, 676.0, 250.0, 686.0])], false);
        assert_eq!(left.align(), Align::Left);
        assert!((left.line_pitch() - 14.0).abs() < 1e-9);
        let right = tb(&[("a", [100.0, 690.0, 300.0, 700.0]), ("bb", [150.0, 676.0, 300.0, 686.0])], false);
        assert_eq!(right.align(), Align::Right);
        let centre = tb(&[("a", [100.0, 690.0, 200.0, 700.0]), ("bb", [120.0, 676.0, 180.0, 686.0])], false);
        assert_eq!(centre.align(), Align::Center);
        assert_eq!(tb(&[("שלום", [100.0, 690.0, 200.0, 700.0])], true).align(), Align::Right);
    }

    fn unzip_names(bytes: &[u8]) -> Vec<String> {
        // Local file headers: "PK\x03\x04", name length at 26, name at 30.
        let mut out = Vec::new();
        let mut i = 0;
        while i + 30 < bytes.len() {
            if &bytes[i..i + 4] == b"PK\x03\x04" {
                let n = u16::from_le_bytes([bytes[i + 26], bytes[i + 27]]) as usize;
                out.push(String::from_utf8_lossy(&bytes[i + 30..i + 30 + n]).into_owned());
            }
            i += 1;
        }
        out
    }

    fn page() -> LayoutPage {
        LayoutPage {
            width: 612.0,
            height: 792.0,
            background: Some(Image {
                ext: "png",
                bytes: vec![0x89, b'P', b'N', b'G'],
                rect: [0.0, 0.0, 612.0, 792.0],
                size: [612.0, 792.0],
                rotation: 0.0,
            }),
            boxes: vec![tb(&[("Invoice <2026> & co", [72.0, 690.0, 200.0, 700.0])], false)],
        }
    }

    #[test]
    fn a_presentation_has_a_slide_per_page_with_its_picture_and_text() {
        let bytes = pptx_layout(&[page(), page()], "Deck");
        let names = unzip_names(&bytes);
        for part in [
            "ppt/presentation.xml",
            "ppt/slides/slide1.xml",
            "ppt/slides/slide2.xml",
            "ppt/media/page1.png",
            "ppt/theme/theme1.xml",
            "ppt/slideMasters/slideMaster1.xml",
        ] {
            assert!(names.iter().any(|n| n == part), "{part} in {names:?}");
        }
        // Sizes: the slide is the page, 612 × 792 pt.
        let slide = slide_box(&page().boxes[0], 3, 792.0);
        assert!(slide.contains("Invoice &lt;2026&gt; &amp; co") && slide.contains("sz=\"1200\"") && slide.contains("b=\"1\""), "{slide}");
        assert!(slide.contains("<a:off x=\"914400\" y=\"1168400\"/>"), "{slide}");
        assert!(slide.contains("wrap=\"none\"") && slide.contains("FF0000") && slide.contains("typeface=\"Calibri\""), "{slide}");
    }

    #[test]
    fn a_word_document_keeps_each_page_as_a_section_with_anchored_boxes() {
        let bytes = docx_layout(&[page(), page()], "Doc");
        let names = unzip_names(&bytes);
        assert!(names.iter().any(|n| n == "word/document.xml") && names.iter().any(|n| n == "word/media/page2.png"), "{names:?}");
        let b = word_box(&page().boxes[0], 7, 792.0);
        assert!(b.contains("relativeFrom=\"page\"") && b.contains("<wp:posOffset>914400</wp:posOffset>") && b.contains("txbxContent"), "{b}");
        assert!(b.contains("w:lineRule=\"exact\"") && b.contains("w:ascii=\"Calibri\"") && b.contains("<w:b/>"), "{b}");
        let rtl = word_box(&tb(&[("שלום", [72.0, 690.0, 200.0, 700.0])], true), 8, 792.0);
        assert!(rtl.contains("<w:bidi/>") && rtl.contains("<w:rtl/>") && rtl.contains("w:val=\"right\""), "{rtl}");
    }
}
