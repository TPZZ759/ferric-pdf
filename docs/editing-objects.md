# Editing shapes, aligning and arranging objects

> **Status:** shipped in this fork (M7, branch agent/objects) · **Revision history:** 2026-10-13 created.

In **Edit a PDF → Edit text and images** a page's non-text artwork can be edited besides text and
pictures: **vector shapes** (a path painted with fill and/or stroke) and **inline images** (`BI … EI`).

## What a shape is

A shape is the path construction operators plus the painting operator that ends them
(`100 100 200 100 re f`). A click selects the topmost shape that *paints* under the pointer: inside a
fill, or within a few points of a line (so a thin rule is easy to pick). A shape as large as the
page (a white page background) does not take the click; select it with an area drag instead.
Shift/Ctrl/Command-click adds shapes, pictures and text to the selection; dragging empty space
selects the objects inside the rectangle. Pages with more than 2500 shapes (maps, CAD) leave the
shapes out of the selection so they stay responsive; `shape_list` still lists them.

## Editing

Only the shape's own bytes are rewritten; every other byte of the stream is copied as it was.

- **Move, resize, rotate, flip**: the shape is wrapped in `q <cm> … Q`. A shape that sits alone in
  its own `q … Q` group (for example with a clip) is wrapped as a whole group, so its clip moves with
  it. A shape that also clips later content (`W f`) can be deleted (its clip stays) but not moved.
- **Fill and outline**: the Edit panel switches them on and off and picks colours; the painting
  operator is changed accordingly (`f`, `S`, `B`, even-odd and close variants kept) and the colour
  is set inside a `q … Q` so nothing after it changes. **Line width** likewise.
- **Delete** removes the shape (a whole one-shape group goes with it).
- Inline images move, resize, turn and delete; they have no fill or outline.

## Align and distribute

With two or more objects selected: align left, centre, right, top, middle, bottom to the edges of
the selection, and with three or more distribute horizontally or vertically so the gaps are equal.
Everything is computed as displayed (a rotated page works), applied as one undo step, and works on
any mix of shapes, pictures, added items and text paragraphs. `object_align` is the tool.

## Arrange (drawing order)

Bring to front, Bring forward, Send backward, Send to back for shapes, inline images, pictures and
Form artwork (`object_arrange`). The objects' bytes are lifted out of the page content and put back
at the new place. Each carries the state it inherited (transform, fill/stroke colours, line style,
transparency, clips the destination lacks) written out again where the destination differs, so the
page looks identical apart from the order. Text counts as a step: an object can pass over it, but
text paragraphs and added items cannot themselves be arranged yet. Objects inside optional content
(layers) or tagged groups are refused rather than pulled out of them.

## Limits

No resize handles on the page for shapes (use the panel, or `shape_edit` `resize`), no editing of
path points, dash/cap styles, patterns, transparency, or shapes drawn inside Form XObjects.
