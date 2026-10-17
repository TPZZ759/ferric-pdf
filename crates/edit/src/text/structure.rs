//! Tagged PDF: the block-level structure element (a paragraph, a heading, a list item, a table
//! cell...) each marked-content id on a page belongs to (ISO 32000-2 §14.7). Lines of different
//! blocks are never grouped into one paragraph, whatever tag their `BDC` carries: Chrome tags
//! every block's content `/NonStruct` and names the element only in the structure tree.

use std::collections::{HashMap, HashSet};

use pdfcraft_cos::{Dict, Document, Object};

/// Deepest structure-tree or number-tree walk followed (they come from the file).
const MAX_DEPTH: usize = 48;
/// Most number-tree nodes visited for one page.
const MAX_NODES: usize = 4096;
/// Most marked-content ids read for one page.
const MAX_MCIDS: usize = 65_536;

/// Structure types that are blocks of text: lines in two of them are two paragraphs.
fn block_type(s: &[u8]) -> bool {
    matches!(
        s,
        b"P" | b"H"
            | b"H1"
            | b"H2"
            | b"H3"
            | b"H4"
            | b"H5"
            | b"H6"
            | b"LI"
            | b"Lbl"
            | b"LBody"
            | b"TD"
            | b"TH"
            | b"Caption"
            | b"TOCI"
            | b"BlockQuote"
            | b"Note"
            | b"Title"
            | b"Figure"
            | b"Formula"
            | b"BibEntry"
            | b"Index"
            | b"Aside"
            | b"FENote"
    )
}

/// Inline structure types: they belong to the block around them.
fn inline_type(s: &[u8]) -> bool {
    matches!(s, b"Span" | b"Link" | b"Quote" | b"Code" | b"Em" | b"Strong" | b"Sub" | b"Annot" | b"Reference" | b"Ruby" | b"Warichu" | b"NonStruct")
}

/// A structure type through the tree's role map (custom types map to standard ones).
fn standard_type(doc: &Document, roles: &Dict, s: Vec<u8>) -> Vec<u8> {
    let mut s = s;
    for _ in 0..8 {
        if block_type(&s) || inline_type(&s) {
            break;
        }
        match roles.get(&s).map(|o| doc.resolve(o)).and_then(|o| o.as_name().map(<[u8]>::to_vec)) {
            Some(next) if next != s => s = next,
            _ => break,
        }
    }
    s
}

/// The value under `key` in number tree `node`.
fn number_tree(doc: &Document, node: &Object, key: i64, depth: usize, visits: &mut usize) -> Option<Object> {
    *visits = visits.saturating_add(1);
    if depth > MAX_DEPTH || *visits > MAX_NODES {
        return None;
    }
    let node = doc.dict(node)?;
    if let Some(limits) = node.get(b"Limits").map(|l| doc.resolve(l)).and_then(|l| l.as_array().cloned())
        && let (Some(lo), Some(hi)) = (limits.first().and_then(Object::as_int), limits.get(1).and_then(Object::as_int))
        && (key < lo || key > hi)
    {
        return None;
    }
    if let Some(nums) = node.get(b"Nums").map(|n| doc.resolve(n)).and_then(|n| n.as_array().cloned()) {
        for pair in nums.chunks(2) {
            if pair.first().and_then(Object::as_int) == Some(key) {
                return pair.get(1).cloned();
            }
        }
    }
    let kids = node.get(b"Kids").map(|k| doc.resolve(k)).and_then(|k| k.as_array().cloned()).unwrap_or_default();
    kids.iter().take(MAX_NODES).find_map(|kid| number_tree(doc, kid, key, depth + 1, visits))
}

/// The block an element is part of: its nearest block-level ancestor (itself included), a list
/// item rather than its label or body, or the element itself when it has no such ancestor and
/// is not inline. Its object number identifies it.
fn block_of(doc: &Document, roles: &Dict, element: &Object) -> Option<u32> {
    let mut at = element.clone();
    let mut seen = HashSet::new();
    let mut first: Option<(u32, bool)> = None;
    for _ in 0..MAX_DEPTH {
        let r = at.as_ref()?;
        if !seen.insert(r.num) {
            break;
        }
        let d = doc.dict(&at)?;
        if d.get(b"Type").and_then(Object::as_name) == Some(b"StructTreeRoot".as_slice()) {
            break;
        }
        let s = standard_type(doc, roles, d.get(b"S").map(|s| doc.resolve(s)).and_then(|s| s.as_name().map(<[u8]>::to_vec)).unwrap_or_default());
        first.get_or_insert((r.num, inline_type(&s)));
        let parent = d.get(b"P").cloned();
        if block_type(&s) {
            // A list item's label and body are one paragraph: the item's.
            if matches!(s.as_slice(), b"Lbl" | b"LBody")
                && let Some(p) = parent.as_ref().filter(|p| p.as_ref().is_some())
                && let Some(pd) = doc.dict(p)
                && let Some(ps) = pd.get(b"S").map(|s| doc.resolve(s)).and_then(|s| s.as_name().map(<[u8]>::to_vec))
                && standard_type(doc, roles, ps) == b"LI"
            {
                return p.as_ref().map(|p| p.num);
            }
            return Some(r.num);
        }
        at = parent?;
    }
    first.filter(|(_, inline)| !inline).map(|(n, _)| n)
}

/// Marked-content id → the object number of the block-level structure element it belongs to,
/// for page `page` (its dictionary). Empty for untagged pages.
pub(crate) fn mcid_blocks(doc: &Document, page: &Dict) -> HashMap<i64, u32> {
    let mut out = HashMap::new();
    let Some(key) = page.get(b"StructParents").map(|k| doc.resolve(k)).and_then(|k| k.as_int()) else { return out };
    let Some(root) = doc.root().map(|r| doc.get(r)).and_then(|c| c.as_dict().cloned()) else { return out };
    let Some(tree) = root.get(b"StructTreeRoot").and_then(|t| doc.dict(t)) else { return out };
    let roles = tree.get(b"RoleMap").and_then(|r| doc.dict(r)).unwrap_or_default();
    let Some(parents) = tree.get(b"ParentTree").cloned() else { return out };
    let mut visits = 0;
    let Some(list) = number_tree(doc, &parents, key, 0, &mut visits) else { return out };
    let Some(list) = doc.resolve(&list).as_array().cloned() else { return out };
    let mut cache: HashMap<u32, Option<u32>> = HashMap::new();
    for (mcid, element) in list.iter().enumerate().take(MAX_MCIDS) {
        let Some(r) = element.as_ref() else { continue };
        let block = *cache.entry(r.num).or_insert_with(|| block_of(doc, &roles, element));
        if let (Some(block), Ok(mcid)) = (block, i64::try_from(mcid)) {
            out.insert(mcid, block);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfcraft_cos::ObjRef;

    fn element(doc: &mut Document, s: &str, parent: Option<ObjRef>) -> ObjRef {
        let mut d = Dict::new();
        d.set(b"S".to_vec(), Object::name(s));
        if let Some(p) = parent {
            d.set(b"P".to_vec(), Object::Ref(p));
        }
        doc.add(Object::Dict(d))
    }

    #[test]
    fn marked_content_maps_to_its_block_through_inline_elements_and_list_items() {
        let mut doc = Document::new_empty();
        let p = element(&mut doc, "P", None);
        let link = element(&mut doc, "Link", Some(p));
        let h = element(&mut doc, "Heading", None);
        let li = element(&mut doc, "LI", None);
        let lbl = element(&mut doc, "Lbl", Some(li));
        let body = element(&mut doc, "LBody", Some(li));
        let mut roles = Dict::new();
        roles.set(b"Heading".to_vec(), Object::name("H1"));
        let list = Object::Array([h, p, link, lbl, body].map(Object::Ref).to_vec());
        let mut nums = Dict::new();
        nums.set(b"Nums".to_vec(), Object::Array(vec![Object::Int(0), list]));
        let mut tree = Dict::new();
        tree.set(b"Type".to_vec(), Object::name("StructTreeRoot"));
        tree.set(b"ParentTree".to_vec(), Object::Dict(nums));
        tree.set(b"RoleMap".to_vec(), Object::Dict(roles));
        let tree = doc.add(Object::Dict(tree));
        let mut catalog = Dict::new();
        catalog.set(b"StructTreeRoot".to_vec(), Object::Ref(tree));
        let catalog = doc.add(Object::Dict(catalog));
        doc.trailer_mut().set(b"Root".to_vec(), Object::Ref(catalog));
        let mut page = Dict::new();
        page.set(b"StructParents".to_vec(), Object::Int(0));
        let map = mcid_blocks(&doc, &page);
        assert_eq!(map.get(&0), Some(&h.num));
        assert_eq!(map.get(&1), Some(&p.num));
        assert_eq!(map.get(&2), Some(&p.num), "a link is part of its paragraph");
        assert_eq!(map.get(&3), Some(&li.num), "a list item's label and body are one block");
        assert_eq!(map.get(&4), Some(&li.num));
        // A cyclic or missing tree is harmless.
        assert!(mcid_blocks(&doc, &Dict::new()).is_empty());
    }
}
