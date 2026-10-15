//! Edit a PDF ▸ Arrange: bring forward / send backward / to front / to back, by lifting the
//! selected objects' bytes out of the page content and putting them back elsewhere in drawing
//! order.
//!
//! An object is lifted as a *unit*: the outermost `q … Q` group that holds only that object (so a
//! crop that belongs to an image travels with it), else the object's own operators. Whatever
//! graphics state the object inherited at its old place (transform, colours, line style,
//! transparency) is written out again in a `q … Q` wrapper at the new place, only where it
//! differs there, so it looks the same afterwards. An object that sits inside a clipping group
//! or a layer cannot leave it; the move is refused with a message instead of changing how the
//! page looks. Text is passed over (it counts as a step) but not itself moved.

use std::collections::BTreeSet;

use pdfcraft_content::{Matrix, Op, parse, serialize_ops};
use pdfcraft_cos::{Dict, Document, Object};

use crate::EditError;
use crate::objects::{MAX_MOVE_OBJECTS, ObjectKind, ObjectTarget};
use crate::pageobj::{GState, Loaded, Scan, ScanKind, ScanObject, inventory_of, load, scan_page};

/// Where the selection goes in the drawing order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrange {
    /// Above everything on the page.
    Front,
    /// One step up: above the next object that is not selected.
    Forward,
    /// One step down.
    Backward,
    /// Below everything on the page.
    Back,
}

const RESET_GS: &[u8] = b"PCGsReset";

/// The new drawing order of `len` objects. Selected objects keep their order among themselves.
fn reorder(len: usize, selected: &BTreeSet<usize>, how: Arrange) -> Vec<usize> {
    let mut current: Vec<usize> = (0..len).collect();
    match how {
        Arrange::Front => {
            current.retain(|i| !selected.contains(i));
            current.extend(selected.iter().copied().filter(|i| *i < len));
        }
        Arrange::Back => {
            current.retain(|i| !selected.contains(i));
            let mut front: Vec<usize> = selected.iter().copied().filter(|i| *i < len).collect();
            front.extend(current);
            current = front;
        }
        Arrange::Forward => {
            for t in selected.iter().rev() {
                let Some(pos) = current.iter().position(|i| i == t) else { continue };
                let next = (pos + 1..current.len()).find(|j| current.get(*j).is_some_and(|i| !selected.contains(i)));
                if let Some(j) = next {
                    current.remove(pos);
                    current.insert(j, *t);
                }
            }
        }
        Arrange::Backward => {
            for t in selected.iter() {
                let Some(pos) = current.iter().position(|i| i == t) else { continue };
                let previous = (0..pos).rev().find(|j| current.get(*j).is_some_and(|i| !selected.contains(i)));
                if let Some(j) = previous {
                    current.remove(pos);
                    current.insert(j, *t);
                }
            }
        }
    }
    current
}

/// Bytes that recreate `src`'s graphics state on top of `dst`'s: the clips `dst` lacks (drawn
/// again from where they were built), the transform, and whatever style differs.
fn restore(src: &GState, dst: &GState, scan: &Scan, loaded: &Loaded, needs_reset: &mut bool) -> Result<Vec<u8>, EditError> {
    let mut out = Vec::new();
    let mut current = dst.ctm;
    let step = |out: &mut Vec<u8>, current: &mut Matrix, target: Matrix| -> Result<(), EditError> {
        if *current == target {
            return Ok(());
        }
        let inverse = current.invert().ok_or_else(|| EditError::Invalid("the destination has no area to arrange into".into()))?;
        let m = target.then(&inverse);
        if !m.0.iter().all(|v| v.is_finite() && v.abs() <= 1e12) {
            return Err(EditError::Invalid("the object cannot be moved that far in the drawing order".into()));
        }
        out.extend_from_slice(&serialize_ops(&[Op::new("cm", m.0.map(Object::Real).to_vec())]));
        *current = target;
        Ok(())
    };
    for clip in src.clip.get(dst.clip.len()..).unwrap_or_default() {
        let info = scan.clips.get(clip).ok_or_else(|| EditError::Invalid("a clipping path of the object could not be found".into()))?;
        step(&mut out, &mut current, info.ctm)?;
        out.extend_from_slice(crate::pageobj::bytes_between(loaded, info.first, clip.saturating_sub(1))?);
        out.extend_from_slice(
            b"
n
",
        );
    }
    step(&mut out, &mut current, src.ctm)?;
    let mut ops = Vec::new();
    let state = |ops: &mut Vec<Op>, list: &[crate::pageobj::StateOp], default: Op| {
        if list.is_empty() {
            ops.push(default);
        } else {
            ops.extend(list.iter().map(|(n, operands)| Op { op: n.clone(), operands: operands.clone(), inline: None, span: 0..0 }));
        }
    };
    if src.fill != dst.fill {
        state(&mut ops, &src.fill, Op::new("g", vec![Object::Int(0)]));
    }
    if src.stroke != dst.stroke {
        state(&mut ops, &src.stroke, Op::new("G", vec![Object::Int(0)]));
    }
    if src.line_width != dst.line_width {
        ops.push(Op::new("w", vec![Object::Real(src.line_width)]));
    }
    if src.cap != dst.cap {
        ops.push(Op::new("J", vec![Object::Int(src.cap)]));
    }
    if src.join != dst.join {
        ops.push(Op::new("j", vec![Object::Int(src.join)]));
    }
    if src.miter != dst.miter {
        ops.push(Op::new("M", vec![Object::Real(src.miter)]));
    }
    if src.dash != dst.dash {
        ops.push(match &src.dash {
            Some(d) => Op::new("d", d.clone()),
            None => Op::new("d", vec![Object::Array(Vec::new()), Object::Int(0)]),
        });
    }
    if src.gs != dst.gs {
        if !dst.gs.is_empty() {
            *needs_reset = true;
            ops.push(Op::new("gs", vec![Object::name("PCGsReset")]));
        }
        for name in &src.gs {
            ops.push(Op { op: b"gs".to_vec(), operands: vec![Object::Name(name.clone())], inline: None, span: 0..0 });
        }
    }
    out.extend_from_slice(&serialize_ops(&ops));
    Ok(out)
}

/// One place to put objects: a byte offset in the joined content and the state and layer there.
struct Dest {
    offset: usize,
    state: GState,
}

/// The nearest compatible place next to unit `anchor`: right after it (`after`) or before it,
/// climbing out of enclosing groups when the object's own clip and layer would not match.
fn destination(scan: &Scan, ops: &[Op], anchor: &ScanObject, after: bool, wants: &ScanObject) -> Option<Dest> {
    let want = wants.before.as_ref()?;
    let ok = |state: &GState, mc: &[usize]| want.clip.starts_with(&state.clip) && mc == wants.mc.as_slice();
    let (offset, state) = if after {
        (ops.get(anchor.unit.1)?.span.end, anchor.after.as_ref()?)
    } else {
        (ops.get(anchor.unit.0)?.span.start, anchor.before.as_ref()?)
    };
    if ok(state, &anchor.mc) {
        return Some(Dest { offset, state: state.clone() });
    }
    let mut enclosing: Vec<_> = scan.scopes.iter().filter(|s| s.open < anchor.unit.0 && s.close > anchor.unit.1 && s.pre.is_some()).collect();
    enclosing.sort_by_key(|s| std::cmp::Reverse(s.open));
    for scope in enclosing {
        let pre = scope.pre.as_ref()?;
        // Leaving the group must not jump over other objects inside it: that would move the
        // selection more than one step (the group cannot be split without changing it).
        let skipped = scan
            .objects
            .iter()
            .any(|o| if after { o.first > anchor.unit.1 && o.first < scope.close } else { o.first < anchor.unit.0 && o.first > scope.open });
        if skipped {
            continue;
        }
        if ok(pre, &scope.mc) {
            let offset = if after { ops.get(scope.close)?.span.end } else { ops.get(scope.open)?.span.start };
            return Some(Dest { offset, state: pre.clone() });
        }
    }
    None
}

/// The scan index of image/Form `index` (an index from `page_images`).
fn image_object(doc: &Document, page: usize, loaded: &Loaded, scan: &Scan, index: usize) -> Result<usize, EditError> {
    let images = crate::images::page_images(doc, page)?;
    let image = images.get(index).ok_or_else(|| EditError::Invalid("a selected image no longer exists".into()))?;
    let (stream, op) = image.location();
    let mut offset = 0_usize;
    for (_, data) in loaded.streams.iter().take(stream) {
        offset = offset.saturating_add(data.len()).saturating_add(1);
    }
    let data = loaded.streams.get(stream).ok_or_else(|| EditError::Invalid("the image stream is missing".into()))?;
    let span = parse(&data.1).ops.get(op).map(|o| o.span.start).ok_or_else(|| EditError::Invalid("the image operation is missing".into()))?;
    let joined = loaded
        .ops
        .iter()
        .position(|o| o.span.start == offset.saturating_add(span) && o.is("Do"))
        .ok_or_else(|| EditError::Invalid("the image could not be located".into()))?;
    scan.objects
        .iter()
        .position(|o| o.kind == ScanKind::Xobject && o.first == joined)
        .ok_or_else(|| EditError::Invalid("the image is not a page object".into()))
}

/// Reorder the selected shapes and images (`ObjectKind::Path` / `ObjectKind::Image` targets).
/// All or nothing; an unchanged order is an error ("already in front").
pub fn arrange_objects(doc: &mut Document, page: usize, targets: &[ObjectTarget], how: Arrange) -> Result<(), EditError> {
    if targets.is_empty() || targets.len() > MAX_MOVE_OBJECTS {
        return Err(EditError::Invalid("select between 1 and 1000 objects to arrange".into()));
    }
    let loaded = load(doc, page)?;
    let scan = scan_page(doc, &loaded, true)?;
    let inventory = inventory_of(&scan, &loaded);
    let mut selected = BTreeSet::new();
    for target in targets {
        let index = match target.kind {
            ObjectKind::Path => *inventory.get(target.index).ok_or_else(|| EditError::Invalid("a selected shape no longer exists".into()))?,
            ObjectKind::Image => image_object(doc, page, &loaded, &scan, target.index)?,
            _ => {
                return Err(EditError::Invalid("only shapes and images can be arranged; text and added items keep their place".into()));
            }
        };
        if !selected.insert(index) {
            return Err(EditError::Invalid("an object was selected more than once".into()));
        }
        let object = scan.objects.get(index).ok_or_else(|| EditError::Invalid("a selected object no longer exists".into()))?;
        if object.tangled || (object.own_clip && !object.scoped) || object.before.is_none() {
            return Err(EditError::Invalid("this object cannot be lifted out of the page content to change its order".into()));
        }
    }
    let order = reorder(scan.objects.len(), &selected, how);
    if order.iter().copied().eq(0..scan.objects.len()) {
        return Err(EditError::Invalid(
            match how {
                Arrange::Front | Arrange::Forward => "the selection is already in front",
                Arrange::Back | Arrange::Backward => "the selection is already at the back",
            }
            .into(),
        ));
    }
    // Which objects have to be lifted: those whose neighbour below changes.
    let original: Vec<usize> = (0..scan.objects.len()).collect();
    let below = |list: &[usize], i: usize| list.iter().position(|x| *x == i).and_then(|p| p.checked_sub(1)).and_then(|p| list.get(p)).copied();
    let mut moving: BTreeSet<usize> = BTreeSet::new();
    for i in &order {
        let under = below(&order, *i);
        if selected.contains(i) && (under != below(&original, *i) || under.is_some_and(|u| moving.contains(&u))) {
            moving.insert(*i);
        }
    }
    let mut edits: Vec<(std::ops::Range<usize>, Vec<u8>)> = Vec::new();
    let data = loaded.pieces.data();
    let mut needs_reset = false;
    let mut placed = BTreeSet::new();
    for (position, &object_index) in order.iter().enumerate() {
        if !moving.contains(&object_index) || placed.contains(&object_index) {
            continue;
        }
        // A run: this object and the moving ones right above it in the new order.
        let run: Vec<usize> = order[position..].iter().copied().take_while(|i| moving.contains(i)).collect();
        let head = scan.objects.get(object_index).ok_or_else(|| EditError::Invalid("a selected object no longer exists".into()))?;
        let dest = match position.checked_sub(1).and_then(|p| order.get(p)) {
            Some(anchor) => scan.objects.get(*anchor).and_then(|a| destination(&scan, &loaded.ops, a, true, head)),
            None => {
                let first = order.iter().find(|i| !moving.contains(i)).and_then(|i| scan.objects.get(*i));
                first.and_then(|a| destination(&scan, &loaded.ops, a, false, head))
            }
        }
        .ok_or_else(|| EditError::Invalid("the object cannot be moved there without splitting a clipping group or crossing a layer; arrange it relative to objects in the same group".into()))?;
        let mut bytes = Vec::new();
        for member in run {
            placed.insert(member);
            let m = scan.objects.get(member).ok_or_else(|| EditError::Invalid("a selected object no longer exists".into()))?;
            let src = m.before.as_ref().ok_or_else(|| EditError::Invalid("the object state is missing".into()))?;
            if !src.clip.starts_with(&dest.state.clip) || m.mc != head.mc {
                return Err(EditError::Invalid("the selected objects sit in different clipping or layer groups".into()));
            }
            let state_ops = restore(src, &dest.state, &scan, &loaded, &mut needs_reset)?;
            let a = loaded.ops.get(m.unit.0).map(|o| o.span.start);
            let b = loaded.ops.get(m.unit.1).map(|o| o.span.end);
            let (Some(a), Some(b)) = (a, b) else { return Err(EditError::Invalid("the object operators are missing".into())) };
            let unit = data.get(a..b).ok_or_else(|| EditError::Invalid("the object bytes are out of range".into()))?;
            bytes.push(b'\n');
            if state_ops.is_empty() {
                bytes.extend_from_slice(unit);
                bytes.push(b'\n');
            } else {
                bytes.extend_from_slice(b"q\n");
                bytes.extend_from_slice(&state_ops);
                bytes.extend_from_slice(unit);
                bytes.extend_from_slice(b"\nQ\n");
            }
        }
        edits.push((dest.offset..dest.offset, bytes));
    }
    for index in &moving {
        let m = scan.objects.get(*index).ok_or_else(|| EditError::Invalid("a selected object no longer exists".into()))?;
        let a = loaded.ops.get(m.unit.0).map(|o| o.span.start);
        let b = loaded.ops.get(m.unit.1).map(|o| o.span.end);
        let (Some(a), Some(b)) = (a, b) else { return Err(EditError::Invalid("the object operators are missing".into())) };
        edits.push((a..b, Vec::new()));
    }
    edits.sort_by_key(|(r, _)| (r.start, r.end));
    if edits.windows(2).any(|w| w[0].0.end > w[1].0.start) {
        return Err(EditError::Invalid("the selected objects overlap in the page content".into()));
    }
    let pieces = loaded.pieces.splice(edits);
    let contents = crate::text::rewritten_contents(doc, &loaded.streams, pieces);
    let resources = if needs_reset { Some(with_reset_gs(doc, &loaded)) } else { None };
    doc.update_dict(loaded.page.obj, |d| {
        d.set(b"Contents".to_vec(), contents);
        if let Some(r) = resources {
            d.set(b"Resources".to_vec(), Object::Dict(r));
        }
    })?;
    Ok(())
}

/// The page's resources with an ExtGState that puts transparency back to plain.
fn with_reset_gs(doc: &mut Document, loaded: &Loaded) -> Dict {
    let mut res = loaded.page.dict.get(b"Resources").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();
    let mut states = res.get(b"ExtGState").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();
    if states.get(RESET_GS).is_none() {
        let mut reset = Dict::new();
        reset.set(b"Type".to_vec(), Object::name("ExtGState"));
        reset.set(b"CA".to_vec(), Object::Int(1));
        reset.set(b"ca".to_vec(), Object::Int(1));
        reset.set(b"BM".to_vec(), Object::name("Normal"));
        reset.set(b"SMask".to_vec(), Object::name("None"));
        let r = doc.add(Object::Dict(reset));
        states.set(RESET_GS.to_vec(), Object::Ref(r));
    }
    res.set(b"ExtGState".to_vec(), Object::Dict(states));
    res
}
