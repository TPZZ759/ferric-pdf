# Editing existing and added images (Image Studio)

In **Edit a PDF**, click any embedded photo, logo, figure, or added image to select it on the
first click whenever the click does not land directly on an editable text block above it.
Full-page vector background templates and full-page OCR scans stay protected behind `Alt`-click so
clicking gaps between words never drags the page background by accident.

## Interactive Canvas Controls

Selecting any existing page image or newly added image displays:

- **8 resize handles**: 4 corner squares preserve aspect ratio by default (hold `Shift` to unlock
  free stretch), and 4 edge midpoint pills scale cleanly along a single axis.
- **Top rotation knob**: positioned 24 px above top-centre; drag smoothly to any angle or hold
  `Shift` to snap to `15°` increments.
- **Live pixel texture preview**: dragging, resizing, or rotating renders the real image pixels
  live with a floating size/DPI or rotation angle badge instead of a hollow wireframe.
- **Magnetic alignment snap guides**: dragging snaps to page edges, page centre, 0.5 in margins,
  and sibling objects; hold `Alt` to bypass snapping.
- **Floating contextual action bar**: hovers above the selected image with 1-click access to
  **Crop**, **Adjust**, **Remove white background**, **Rotate 90° CCW/CW**, **Flip H/V**,
  **Bring forward / Send backward**, **Duplicate**, **Copy image**, **Replace**, **Save as**, and
  **Delete**.

## Interactive Visual Crop Mode

Click **Crop** on the floating action bar or in the **Image Studio** side panel to enter visual
crop mode:

- Drag the white L-bracket corners, edge bars, or pan the kept interior over a dimmed outer mask
  with rule-of-thirds guides.
- Choose an aspect-ratio preset (`Free`, `Original`, `1:1`, `4:3`, `16:9`), then click **Apply**
  (non-destructive PDF clip path — hidden pixels remain in the file) or **Discard** (destructive
  pixel crop — trims pixels and embeds a smaller bitmap while preserving other placements of the
  original XObject).
- Press `Esc` or **Cancel** to exit crop mode without modifying the image.

## Executive Image Studio Side Panel

With any single image (existing or added) selected in **Edit a PDF**, the left panel opens
**Image Studio**:

- **Resolution & DPI Quality Card**: shows native pixel dimensions, physical size, effective DPI,
  and a colour-coded sharpness badge (`Low res`, `Acceptable`, `Sharp`, `Oversized`), plus a
  1-click **Optimize 150 DPI** button when an image exceeds 300 DPI.
- **Quick Magic**: 1-click **Auto-Enhance** (1st–99th percentile histogram auto-levels + mild
  clarity), **Remove White BG** (edge-flood or global background removal with tolerance, edge
  feathering, target colour, and smooth `/SMask`), **Greyscale**, **B&W Scan** (Sauvola adaptive
  threshold), and **Invert**.
- **Tone & Clarity**: Brightness, Contrast, Saturation, Exposure, Sharpness, and live **Opacity**
  (`5–100%`).
- **Style & Frame**: antialiased **Corner Radius** (`0–50%`, where `50%` creates a circle/oval
  alpha mask) and vector **Border** (width in points + RGB colour).
- **Transform, Arrange & Actions**: Crop, 90° CCW/CW, Flip H/V, exact angle rotation, Z-order
  arrange (for page images), Replace, Duplicate, Copy Image, Save As, and Delete.

## Nested Form XObject Support

Word, PowerPoint, Figma, Canva, Chrome, and InDesign frequently wrap placed photos inside
single-image **Form XObjects**. PdfCraft inspects nested Form streams and exposes their primary
raster image (`raster_object()` / `has_inner_raster`), so **Replace Image**, **Save Image As**,
**Image Studio adjustments**, **Remove White BG**, **Crop**, and **effective DPI diagnostics**
work seamlessly without disturbing sibling placements or other pages. Pure vector/multi-image
Form artwork continues to edit as a group (move, resize, rotate, flip, opacity, border, duplicate,
arrange, delete).

## Clipboard, Keyboard & Drag-and-Drop

- **`Ctrl+V` / `⌘V`**: paste a screenshot or copied image directly from the system clipboard onto
  the current page (auto-sized within 60% of page dimensions and selected immediately).
- **`Ctrl+C` / `⌘C`**: copy the selected image's real RGBA bitmap to the OS clipboard when no text
  is selected (ready to paste into Word, Outlook, PowerPoint, or Slack).
- **`Ctrl+D` / `⌘D`**: duplicate the selected image with a `+18 pt` offset as one undoable step.
- **Arrow keys**: nudge the selected image by `1 pt` (`Shift+Arrow` for `10 pt`).
- **Drag-and-Drop**: dropping any supported image file (`png`, `jpg`, `jpeg`, `webp`, `tif`,
  `tiff`, `gif`, `bmp`, `jp2`, `j2k`, `jpx`) onto an open PDF in Edit mode places it directly onto
  the active page and selects it.

## Clipping Paths & Geometry Fidelity

Selection frames follow the visible portion of artwork after page and path clipping. Clicking
editable text takes precedence over overlapping artwork, including labels inside an image's
visible rectangle. Hidden image placements have no selection frame. Bezier extrema determine
curved-path frames, and hit testing evaluates actual clipping paths with their nonzero or even-odd
fill rule so holes and empty corners do not intercept clicks. Exclusive crops transform together
with their image; shared clips stay fixed without moving neighbouring text or artwork.

## Automation & MCP Tools

- `page_images`: lists all raster images and Form artwork on a page in drawing order with
  `image` (1-based), `rect`, `visible_rect`, `kind` (`"image"` / `"form"`), `pixels`,
  `has_inner_raster`, `effective_dpi`, `dpi_rating` (`"low_res"`, `"acceptable"`, `"sharp"`,
  `"oversized"`, or `null` for pure vector Forms), and `name`.
- `image_hit`: hit-tests `[x, y]` in top-left-origin points against placements and clipping paths.
- `image_edit`: supports `move` (`rect`), `rotate` (`quarters` or `degrees`), `crop` (`rect`),
  `crop_pixels` (`rect`), `flip_horizontal`, `flip_vertical`, `replace` (`path`), `opacity`
  (`opacity: 0..1`), `duplicate` (`dx`, `dy`), `border` (`width`, `color`), `adjust`
  (`brightness`, `contrast`, `saturation`, `exposure`, `sharpen`, `auto_enhance`, `greyscale`,
  `bw_sauvola`, `invert`, `remove_white_bg`, `bg_tolerance`, `bg_feather`, `bg_border_flood`,
  `corner_radius_pct`, `target_max_dpi`), and `delete`. Every action is a single undoable step.
- `image_save`: writes a raster image (direct or single-image Form) to disk (JPEG unchanged,
  other formats as PNG).
