//! Edit a PDF ▸ vector shapes, alignment, arranging and image cropping through the tools.

use std::path::PathBuf;

use pdfcraft_automation::{Automation, Content, ToolError};
use serde_json::{Value, json};

/// One 600 × 800 page: four vector shapes, a caption and a 4 × 2 picture drawn at (400, 600).
fn shapes_pdf() -> Vec<u8> {
    let content = "1 0 0 rg 100 100 200 100 re f\n0 0 1 rg 150 150 200 100 re f\nq 2 0 0 2 0 0 cm 0 1 0 rg 200 200 50 50 re f Q\n0 0 0 RG 4 w 50 600 m 300 600 l S\nBT /F1 12 Tf 72 700 Td (Caption) Tj ET\nq 100 0 0 50 400 600 cm /Im0 Do Q";
    let objs: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /XObject << /Im0 6 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /Type /XObject /Subtype /Image /Width 4 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 8 >>\nstream\n\u{0}\u{0}\u{0}\u{0}\u{0}\u{0}\u{0}\u{0}\nendstream".into(),
    ];
    let mut bytes = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = bytes.len();
    bytes.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offsets {
        bytes.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    bytes.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    bytes
}

#[track_caller]
fn workdir(test: &str) -> PathBuf {
    let caller = std::panic::Location::caller();
    let dir = std::env::temp_dir().join(format!("pdfcraft-objects-{test}-{}-{}", std::process::id(), caller.line()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("shapes.pdf"), shapes_pdf()).unwrap();
    dir
}

fn ok(a: &mut Automation, tool: &str, args: Value) -> Value {
    match a.call(tool, &args) {
        Ok(mut c) => match c.remove(0) {
            Content::Json(v) => v,
            other => panic!("{tool}: expected JSON, got {other:?}"),
        },
        Err(e) => panic!("{tool} {args}: {e}"),
    }
}

fn rect_of(v: &Value) -> Vec<f64> {
    v.as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect()
}

fn open(dir: &PathBuf) -> (Automation, u64) {
    let mut a = Automation::new().with_root(dir).unwrap().with_clock(|| 1_700_000_000);
    let doc = ok(&mut a, "doc_open", json!({"path":"shapes.pdf"}))["doc"].as_u64().unwrap();
    (a, doc)
}

#[test]
fn vector_shapes_are_listed_and_edited_through_tools() {
    let dir = workdir("edit");
    let (mut a, doc) = open(&dir);
    let list = ok(&mut a, "shape_list", json!({"doc":doc,"page":1}));
    assert_eq!(list["count"], 4);
    assert_eq!(list["shapes"][0]["fill"], "#FF0000");
    assert_eq!(rect_of(&list["shapes"][0]["rect"]), vec![100.0, 600.0, 300.0, 700.0], "top-left-origin points");
    assert_eq!(list["shapes"][3]["stroke"], "#000000");
    assert_eq!(list["shapes"][3]["line_width"], 4.0);
    // The shapes are in the mixed inventory beside the caption and the picture.
    let inventory = ok(&mut a, "object_list", json!({"doc":doc,"page":1}));
    let kinds: Vec<&str> = inventory["objects"].as_array().unwrap().iter().map(|o| o["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds.iter().filter(|k| **k == "path").count(), 4);
    assert!(kinds.contains(&"image") && kinds.contains(&"text"));
    // Move, recolour, resize, flip, delete: one undo step each, named.
    let r = ok(&mut a, "shape_edit", json!({"doc":doc,"page":1,"shape":1,"action":"move","offset":[10,20]}));
    assert_eq!(r["undo"], "Transform shape");
    let r = ok(&mut a, "shape_edit", json!({"doc":doc,"page":1,"shape":1,"action":"style","fill":"#00AA00","stroke":"#0000FF","line_width":3}));
    assert_eq!(r["undo"], "Change shape style");
    let moved = ok(&mut a, "shape_list", json!({"doc":doc,"page":1}));
    assert_eq!(moved["shapes"][0]["fill"], "#00AA00");
    assert_eq!(moved["shapes"][0]["stroke"], "#0000FF");
    assert_eq!(rect_of(&moved["shapes"][0]["rect"]), vec![108.5, 618.5, 311.5, 721.5]);
    ok(&mut a, "shape_edit", json!({"doc":doc,"page":1,"shape":2,"action":"resize","rect":[200,500,260,540]}));
    assert_eq!(rect_of(&ok(&mut a, "shape_list", json!({"doc":doc,"page":1}))["shapes"][1]["rect"]), vec![200.0, 500.0, 260.0, 540.0]);
    ok(&mut a, "shape_edit", json!({"doc":doc,"page":1,"shape":2,"action":"flip_horizontal"}));
    ok(&mut a, "shape_edit", json!({"doc":doc,"page":1,"shape":3,"action":"rotate","degrees":90}));
    for bad in [
        json!({"shape":9,"action":"delete"}),
        json!({"shape":1,"action":"spin"}),
        json!({"shape":1,"action":"style"}),
        json!({"shape":1,"action":"style","fill":"not-a-colour"}),
        json!({"shape":4,"action":"style","stroke":"none"}),
        json!({"shape":1,"action":"move","offset":[1]}),
    ] {
        let mut args = bad.clone();
        args["doc"] = json!(doc);
        args["page"] = json!(1);
        assert!(matches!(a.call("shape_edit", &args), Err(ToolError::InvalidArgs(_) | ToolError::Failed(_))), "{bad}");
    }
    ok(&mut a, "shape_edit", json!({"doc":doc,"page":1,"shape":4,"action":"delete"}));
    assert_eq!(ok(&mut a, "shape_list", json!({"doc":doc,"page":1}))["count"], 3);
    ok(&mut a, "edit_undo", json!({"doc":doc}));
    assert_eq!(ok(&mut a, "shape_list", json!({"doc":doc,"page":1}))["count"], 4);
    // Saved and reopened, the shapes are the same.
    ok(&mut a, "doc_save", json!({"doc":doc,"path":"out.pdf"}));
    let reopened = ok(&mut a, "doc_open", json!({"path":"out.pdf"}))["doc"].as_u64().unwrap();
    assert_eq!(ok(&mut a, "shape_list", json!({"doc":reopened,"page":1}))["shapes"], ok(&mut a, "shape_list", json!({"doc":doc,"page":1}))["shapes"]);
    let text = ok(&mut a, "text_extract", json!({"doc":reopened}));
    assert!(text["pages"][0]["text"].as_str().unwrap().contains("Caption"));
}

fn pick(inventory: &Value, kind: &str, n: usize) -> Value {
    let mut seen = 0;
    for o in inventory["objects"].as_array().unwrap() {
        if o["kind"] == kind {
            seen += 1;
            if seen == n {
                return json!({"kind":o["kind"],"index":o["index"]});
            }
        }
    }
    panic!("no {kind} {n}")
}

#[test]
fn objects_are_aligned_distributed_and_arranged_through_tools() {
    let dir = workdir("align");
    let (mut a, doc) = open(&dir);
    let inventory = ok(&mut a, "object_list", json!({"doc":doc,"page":1}));
    let (p1, p2, p3) = (pick(&inventory, "path", 1), pick(&inventory, "path", 2), pick(&inventory, "path", 3));
    let r = ok(&mut a, "object_align", json!({"doc":doc,"page":1,"generation":inventory["generation"],"objects":[p1,p2],"align":"left"}));
    assert_eq!(r["undo"], "Align objects");
    assert_eq!(r["moved"], 1);
    let aligned = ok(&mut a, "shape_list", json!({"doc":doc,"page":1}));
    assert_eq!(rect_of(&aligned["shapes"][0]["rect"])[0], rect_of(&aligned["shapes"][1]["rect"])[0]);
    // Refusals: a stale generation, nothing left to do, too few for distributing.
    assert!(a.call("object_align", &json!({"doc":doc,"page":1,"generation":0,"objects":[p1,p2],"align":"top"})).is_err());
    assert!(a.call("object_align", &json!({"doc":doc,"page":1,"objects":[p1,p2],"align":"distribute_horizontal"})).is_err());
    assert!(a.call("object_align", &json!({"doc":doc,"page":1,"objects":[p1,p2],"align":"left"})).is_err(), "already aligned");
    let r = ok(&mut a, "object_align", json!({"doc":doc,"page":1,"objects":[p1,p2,p3],"align":"distribute_vertical"}));
    assert_eq!(r["undo"], "Distribute objects");
    let spaced = ok(&mut a, "shape_list", json!({"doc":doc,"page":1}));
    let top = |i: usize| rect_of(&spaced["shapes"][i]["rect"]);
    // Sorted by their tops, the gaps between the three are equal.
    let mut rows: Vec<(f64, f64)> = (0..3).map(|i| (top(i)[1], top(i)[3])).collect();
    rows.sort_by(|x, y| x.0.total_cmp(&y.0));
    assert!(((rows[1].0 - rows[0].1) - (rows[2].0 - rows[1].1)).abs() < 0.05, "{rows:?}");

    // Arrange: the first shape to the front; the picture to the back.
    let before = ok(&mut a, "shape_list", json!({"doc":doc,"page":1}));
    let r = ok(&mut a, "object_arrange", json!({"doc":doc,"page":1,"objects":[p1],"order":"front"}));
    assert_eq!(r["undo"], "Bring to front");
    let after = ok(&mut a, "shape_list", json!({"doc":doc,"page":1}));
    assert_eq!(after["shapes"][3]["rect"], before["shapes"][0]["rect"]);
    assert_eq!(after["shapes"][3]["fill"], before["shapes"][0]["fill"]);
    let image = json!({"kind":"image","index":1});
    ok(&mut a, "object_arrange", json!({"doc":doc,"page":1,"objects":[image],"order":"back"}));
    assert!(a.call("object_arrange", &json!({"doc":doc,"page":1,"objects":[image],"order":"back"})).is_err(), "already at the back");
    assert!(a.call("object_arrange", &json!({"doc":doc,"page":1,"objects":[{"kind":"text","index":1}],"order":"front"})).is_err());
    assert!(a.call("object_arrange", &json!({"doc":doc,"page":1,"objects":[image],"order":"sideways"})).is_err());
    assert_eq!(ok(&mut a, "page_images", json!({"doc":doc,"page":1}))["count"], 1);
    ok(&mut a, "doc_save", json!({"doc":doc,"path":"out.pdf"}));
    let reopened = ok(&mut a, "doc_open", json!({"path":"out.pdf"}))["doc"].as_u64().unwrap();
    assert_eq!(ok(&mut a, "shape_list", json!({"doc":reopened,"page":1}))["shapes"], ok(&mut a, "shape_list", json!({"doc":doc,"page":1}))["shapes"]);
    assert_eq!(
        ok(&mut a, "page_images", json!({"doc":reopened,"page":1}))["images"][0]["rect"],
        ok(&mut a, "page_images", json!({"doc":doc,"page":1}))["images"][0]["rect"]
    );
}

#[test]
fn images_are_cropped_and_turned_freely_through_tools() {
    let dir = workdir("crop");
    let (mut a, doc) = open(&dir);
    let before = ok(&mut a, "page_images", json!({"doc":doc,"page":1}));
    assert_eq!(rect_of(&before["images"][0]["rect"]), vec![400.0, 150.0, 500.0, 200.0]);
    let r = ok(&mut a, "image_edit", json!({"doc":doc,"page":1,"image":1,"action":"crop","rect":[425,160,475,190]}));
    assert_eq!(r["undo"], "Crop image");
    let cropped = ok(&mut a, "page_images", json!({"doc":doc,"page":1}));
    assert_eq!(rect_of(&cropped["images"][0]["visible_rect"]), vec![425.0, 160.0, 475.0, 190.0]);
    assert_eq!(cropped["images"][0]["rect"], before["images"][0]["rect"], "the pixels are kept, only hidden");
    assert!(a.call("image_edit", &json!({"doc":doc,"page":1,"image":1,"action":"crop","rect":[0,0,10,10]})).is_err());
    assert!(a.call("image_edit", &json!({"doc":doc,"page":1,"image":1,"action":"crop"})).is_err());
    ok(&mut a, "image_edit", json!({"doc":doc,"page":1,"image":1,"action":"rotate","degrees":45}));
    assert!(a.call("image_edit", &json!({"doc":doc,"page":1,"image":1,"action":"rotate","degrees":"x"})).is_err());
    ok(&mut a, "edit_undo", json!({"doc":doc}));
    ok(&mut a, "edit_undo", json!({"doc":doc}));
    assert_eq!(ok(&mut a, "page_images", json!({"doc":doc,"page":1})), before);
}

fn render(a: &mut Automation, doc: u64) -> Vec<u8> {
    match a.call("page_render", &json!({"doc":doc,"page":1,"dpi":50})).unwrap().remove(0) {
        Content::Png { data, .. } => data,
        other => panic!("expected a PNG, got {other:?}"),
    }
}

/// Real pages (set PDFCRAFT_CORPUS to the corpus folder): moving a shape one step forward and back
/// again must leave the rendered page exactly as it was, which fails if the inherited state of
/// the lifted bytes (transform, colour, line style, transparency, clips) is not restored.
#[test]
fn corpus_pages_render_the_same_after_arranging_a_shape_forward_and_back() {
    let Ok(corpus) = std::env::var("PDFCRAFT_CORPUS") else { return };
    let mut checked = 0;
    let mut skipped = 0;
    for sub in ["word", "chrome", "reportlab"] {
        let Ok(entries) = std::fs::read_dir(std::path::Path::new(&corpus).join(sub)) else { continue };
        let mut files: Vec<_> = entries.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "pdf")).collect();
        files.sort();
        for file in files.into_iter().take(40) {
            let name = format!("{sub}/{}", file.file_name().unwrap().to_string_lossy());
            let mut a = Automation::new().with_root(std::path::Path::new(&corpus)).unwrap();
            let Ok(mut opened) = a.call("doc_open", &json!({"path":name})) else { continue };
            let Content::Json(v) = opened.remove(0) else { continue };
            let doc = v["doc"].as_u64().unwrap();
            let Ok(mut listed) = a.call("shape_list", &json!({"doc":doc,"page":1})) else { continue };
            let Content::Json(list) = listed.remove(0) else { continue };
            let shapes = list["shapes"].as_array().cloned().unwrap_or_default();
            if shapes.is_empty() {
                continue;
            }
            let baseline = render(&mut a, doc);
            let step = (shapes.len() / 6).max(1);
            for k in (0..shapes.len()).step_by(step).take(6) {
                let (rect, fill, stroke) = (shapes[k]["rect"].clone(), shapes[k]["fill"].clone(), shapes[k]["stroke"].clone());
                let forward = a.call("object_arrange", &json!({"doc":doc,"page":1,"objects":[{"kind":"path","index":k + 1}],"order":"forward"}));
                if forward.is_err() {
                    continue; // already on top, in a layer, or inside a group it cannot leave
                }
                // Find the shape again by what it looks like and send it back one step.
                let again = ok(&mut a, "shape_list", json!({"doc":doc,"page":1}));
                let matches: Vec<usize> = again["shapes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s["rect"] == rect && s["fill"] == fill && s["stroke"] == stroke)
                    .map(|(i, _)| i)
                    .collect();
                if matches.len() != 1 {
                    ok(&mut a, "edit_undo", json!({"doc":doc}));
                    continue;
                }
                let back =
                    a.call("object_arrange", &json!({"doc":doc,"page":1,"objects":[{"kind":"path","index":matches[0] + 1}],"order":"backward"}));
                if let Err(e) = back {
                    eprintln!("{name}: shape {} cannot go back: {e}", k + 1);
                    ok(&mut a, "edit_undo", json!({"doc":doc}));
                    skipped += 1;
                    continue;
                }
                assert!(render(&mut a, doc) == baseline, "{name}: shape {} did not render the same after forward and backward", k + 1);
                ok(&mut a, "edit_undo", json!({"doc":doc}));
                ok(&mut a, "edit_undo", json!({"doc":doc}));
                checked += 1;
            }
        }
    }
    eprintln!("arranged forward and back on {checked} corpus shapes ({skipped} could not go back)");
}

/// A real picture (PDFCRAFT_CORPUS): a clip crop hides, and a pixel crop really cuts a smaller
/// image whose placement is where those pixels were.
#[test]
fn corpus_picture_is_cropped_by_clip_and_by_pixels() {
    let Ok(corpus) = std::env::var("PDFCRAFT_CORPUS") else { return };
    let mut tried = 0;
    for file in ["chrome/colors-images.pdf", "word/picture.pdf", "word/textbox.pdf", "chrome/invoice.pdf", "chrome/letter.pdf", "chrome/resume.pdf"] {
        let mut a = Automation::new().with_root(std::path::Path::new(&corpus)).unwrap();
        let Ok(mut opened) = a.call("doc_open", &json!({"path":file})) else { continue };
        let Content::Json(v) = opened.remove(0) else { continue };
        let doc = v["doc"].as_u64().unwrap();
        let images = ok(&mut a, "page_images", json!({"doc":doc,"page":1}));
        let Some((n, first)) =
            images["images"].as_array().and_then(|l| l.iter().enumerate().find(|(_, i)| i["kind"] == "image" && i["visible_rect"].is_array()))
        else {
            continue;
        };
        let (n, first) = (n + 1, first.clone());
        let r = rect_of(&first["visible_rect"]);
        let (w, h) = (r[2] - r[0], r[3] - r[1]);
        let keep = json!([r[0] + w * 0.25, r[1] + h * 0.25, r[2] - w * 0.25, r[3] - h * 0.25]);
        let baseline = render(&mut a, doc);
        ok(&mut a, "image_edit", json!({"doc":doc,"page":1,"image":n,"action":"crop","rect":keep}));
        assert_ne!(render(&mut a, doc), baseline, "{file}: the crop changed the page");
        let cropped = ok(&mut a, "page_images", json!({"doc":doc,"page":1}));
        assert_eq!(cropped["images"][n - 1]["pixels"], first["pixels"], "pixels are only hidden");
        ok(&mut a, "edit_undo", json!({"doc":doc}));
        ok(&mut a, "image_edit", json!({"doc":doc,"page":1,"image":n,"action":"crop_pixels","rect":keep}));
        let cut = ok(&mut a, "page_images", json!({"doc":doc,"page":1}));
        let [pw, ph] = [first["pixels"][0].as_f64().unwrap(), first["pixels"][1].as_f64().unwrap()];
        let [nw, nh] = [cut["images"][n - 1]["pixels"][0].as_f64().unwrap(), cut["images"][n - 1]["pixels"][1].as_f64().unwrap()];
        assert!((nw - pw / 2.0).abs() <= 1.5 && (nh - ph / 2.0).abs() <= 1.5, "{file}: {nw}x{nh} of {pw}x{ph}");
        let placed = rect_of(&cut["images"][n - 1]["rect"]);
        assert!(
            (placed[0] - keep[0].as_f64().unwrap()).abs() < 3.0 && (placed[3] - keep[3].as_f64().unwrap()).abs() < 3.0,
            "{file}: {placed:?} vs {keep}"
        );
        eprintln!("{file}: image {n} {pw}x{ph} cropped to {nw}x{nh}");
        tried += 1;
    }
    eprintln!("{tried} corpus pictures cropped");
}
