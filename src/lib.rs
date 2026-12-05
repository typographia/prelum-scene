//! The scene: a page's box list as a flat, ordered list of drawing ops.
//!
//! The box list is what TeX laid out; the scene is what a renderer draws.
//! `docs/07-spec.md` 6.3 fixes the rules: the list is flat and ordered, order
//! is meaning, a shape keeps its kind, text carries resolved metrics, and
//! every op carries the source span it came from.
//!
//! The walk here is the only place that knows the geometry of a box list.  It
//! turns a vertical box into absolute coordinates with the origin at the page's
//! top left corner and y growing downwards, which is the SVG convention, so
//! the writer never has to flip anything.
//!
//! No floats: a coordinate is a scaled point count, and the only conversion is
//! `prelum_box::print_scaled` in the writer.

use prelum_box::{GlueSetting, LeaderKind, Leaders, Node, Scaled, VList};
pub use prelum_input::SourceSpan;

/// The identity of a font inside one scene: an index into [`Scene::fonts`].
///
/// Font identifiers are dense and assigned on first use, so a scene with one
/// font has exactly one entry even when the page used it for every glyph.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub struct FontId(pub u16);

/// A font the scene refers to.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Font {
    /// The metric file's name, which is what the writer puts in `font-family`.
    pub name: Box<[u8]>,
    /// The size the font was loaded at, in scaled points.
    pub size: Scaled,
}

impl Default for Font {
    /// The font a glyph refers to when the caller supplied none: the null
    /// font, which draws nothing.
    fn default() -> Self {
        Font {
            name: b"nullfont".to_vec().into_boxed_slice(),
            size: 0,
        }
    }
}

/// One glyph of a text run: the character code and the advance it took.
///
/// The advance is resolved: it is the width the layout gave the glyph, after
/// any ligature or kern.  Nothing downstream measures a font.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PlacedGlyph {
    /// The character code in the font, which is a TFM code, not Unicode.
    pub code: u32,
    /// The horizontal advance, in scaled points.
    pub advance: Scaled,
}

/// A point on the page, in scaled points from its top left corner, y down.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Point {
    /// Distance from the left edge.
    pub x: Scaled,
    /// Distance from the top edge, downwards.
    pub y: Scaled,
}

/// One step of a path.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Segment {
    /// The start of another subpath.
    Move(Point),
    /// A straight line to a point.
    Line(Point),
    /// A cubic Bézier curve: two control points and the end point.
    Cubic {
        /// The first control point.
        control1: Point,
        /// The second control point.
        control2: Point,
        /// The end point.
        to: Point,
    },
    /// A straight line back to where the path started.
    Close,
}

/// How a path is painted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Paint {
    /// Fill it, with the non-zero winding rule.
    Fill,
    /// Fill it, with the even-odd rule.
    Eofill,
    /// Stroke its outline.
    Stroke,
}

/// A gradient a path is filled with, in page coordinates.
///
/// pgf asks for one the way PDF does -- a `/Shading` inside a
/// `/PatternType 2` pattern -- and the writer turns it into an SVG
/// `<linearGradient>` or `<radialGradient>`.
#[derive(Clone, PartialEq, Debug)]
pub enum Shading {
    /// A colour that runs from one point to another.
    Linear {
        /// Where the colour starts.
        from: Point,
        /// Where it ends.
        to: Point,
        /// The colour at each fraction of the way along, 0 to 1.
        stops: Vec<(f64, Colour)>,
    },
    /// A colour that runs between two circles.
    Radial {
        /// The inner circle's centre.
        from: Point,
        /// Its radius.
        from_radius: Scaled,
        /// The outer circle's centre.
        to: Point,
        /// Its radius.
        to_radius: Scaled,
        /// The colour at each fraction of the way along.
        stops: Vec<(f64, Colour)>,
    },
}

/// A tiling pattern: one tile, repeated.
#[derive(Clone, PartialEq, Debug)]
pub struct Tiling {
    /// The tile's box: its top-left and bottom-right corners.
    pub bbox: [Point; 2],
    /// Pattern space -> page, as SVG writes `patternTransform`.
    pub matrix: [f64; 6],
    /// How far the next tile is across.
    pub xstep: Scaled,
    /// How far the next tile is down.
    pub ystep: Scaled,
    /// The tile's drawing, in page coordinates.
    pub tile: Vec<TileShape>,
}

/// One painted path of a transparency mask; its luminance is the alpha.
#[derive(Clone, PartialEq, Debug)]
pub struct MaskShape {
    /// Where it starts.
    pub start: Point,
    /// The steps that follow.
    pub segments: Vec<Segment>,
    /// Whether it is filled or stroked.
    pub paint: Paint,
    /// Its colour: luminance is the alpha.
    pub colour: Colour,
    /// The line width, for a stroke.
    pub width: Scaled,
    /// The corner join of a stroke: 0 mitre, 1 round, 2 bevel.
    pub join: u8,
    /// How far a mitre may run past the join, in line widths.
    pub miter: f64,
    /// A gradient it is filled with, when the mask is a fade.
    pub shading: Option<Shading>,
}

/// One painted path of a tile.
#[derive(Clone, PartialEq, Debug)]
pub struct TileShape {
    /// Where it starts.
    pub start: Point,
    /// The steps that follow.
    pub segments: Vec<Segment>,
    /// Whether it is filled or stroked.
    pub paint: Paint,
    /// Its colour.
    pub colour: Colour,
    /// The line width, for a stroke.
    pub width: Scaled,
    /// The corner join of a stroke: 0 mitre, 1 round, 2 bevel.
    pub join: u8,
    /// How far a mitre may run past the join, in line widths.
    pub miter: f64,
    /// How much of the page it hides.
    pub opacity: f64,
}

/// A colour, in the forms the `ps:` operators give it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Colour {
    /// `setgray`: one level, 0 is black.
    Gray(u8),
    /// `setrgbcolor`.
    Rgb(u8, u8, u8),
}

impl Colour {
    /// The colour as `#rrggbb`.
    #[must_use]
    pub fn hex(self) -> String {
        match self {
            Colour::Gray(g) => format!("#{g:02x}{g:02x}{g:02x}"),
            Colour::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        }
    }
}

/// One drawing or non-drawing op.
///
/// Coordinates are scaled points with the origin at the page's top left
/// corner, x to the right and y downwards.
#[derive(Clone, PartialEq, Debug)]
pub enum Op {
    /// A filled rectangle: a TeX rule.
    Rect {
        /// The left edge.
        x: Scaled,
        /// The top edge.
        y: Scaled,
        /// The width.
        width: Scaled,
        /// The height, downwards.
        height: Scaled,
        /// The fill colour.  A rule shipped inside a picture takes the
        /// colour the program left current, so a block is not always black.
        colour: Colour,
        /// A turned frame's matrix, when the rule is not axis-aligned.  The
        /// box is then the rule in its own space and the matrix places it,
        /// which is what keeps a turned rule a `<rect>` -- the gate counts
        /// those against the DVI's `setrule`.
        turn: Option<[f64; 6]>,
        /// How much of the page the fill hides, 1 when opaque.
        opacity: f64,
        /// Where it came from.
        span: SourceSpan,
    },
    /// A path: one `\draw` or `\fill` of a figure.
    Path {
        /// Where the path starts.
        start: Point,
        /// The steps that follow.
        segments: Vec<Segment>,
        /// Whether it is filled or stroked.
        paint: Paint,
        /// Its colour.
        colour: Colour,
        /// The line width, in scaled points.  Zero for a fill.
        width: Scaled,
        /// The dash pattern, empty when the line is solid.
        dash: Vec<Scaled>,
        /// The corner join of a stroke: 0 mitre, 1 round, 2 bevel.
        join: u8,
        /// The end cap of a stroke: 0 butt, 1 round, 2 projecting.
        cap: u8,
        /// How far a mitre may run past the join, in line widths.  PostScript
        /// defaults to 10 and pgf raises it with `miter limit=`.
        miter: f64,
        /// How much of the page the paint hides, 1 when opaque.
        opacity: f64,
        /// A gradient it is filled with, when the program set one instead
        /// of a flat colour.
        shading: Option<Shading>,
        /// A tiling pattern it is filled with instead.
        tiling: Option<Tiling>,
        /// The blend mode its paint mixes with, from `.setblendmode`.
        blend: Option<String>,
        /// The transparency mask it is painted through, if one is current.
        mask: Option<u64>,
        /// Where it came from.
        span: SourceSpan,
    },
    /// A run of glyphs of one font on one baseline.
    Text {
        /// The left edge of the first glyph.
        x: Scaled,
        /// The baseline.
        y: Scaled,
        /// The font.
        font: FontId,
        /// The sum of the advances.
        width: Scaled,
        /// The glyphs, in order.
        glyphs: Vec<PlacedGlyph>,
        /// The transformation the run is drawn under, when a picture has
        /// one: dvips draws text with `moveto` and `show` inside the
        /// current transformation, so a rotated picture rotates its text.
        /// `x` and `y` are in the picture's own space then, not the page's.
        matrix: Option<[f64; 6]>,
        /// The colour the run is drawn in: dvips's text takes the one the
        /// last `setgray` or `color` special left, so a red node is red
        /// through the same machinery a red path is.
        colour: Colour,
        /// How much of the page the run hides, 1 when opaque.
        opacity: f64,
        /// Where the run came from.
        span: SourceSpan,
    },
    /// Everything painted from here until the matching `Unclip` stays
    /// inside this shape.  pgf clips by narrowing the current path and
    /// wrapping the drawing in a `pgfs`/`pgfr` scope, so the pair lines up
    /// with a `gsave`/`grestore`.
    Clip {
        /// Where the outline starts.
        start: Point,
        /// The steps that follow, closed.
        segments: Vec<Segment>,
        /// Whether the even-odd rule decides the inside.
        even_odd: bool,
        /// Where it came from.
        span: SourceSpan,
    },
    /// A transparency mask: paint that is an alpha channel.
    Mask {
        /// The id later paths use.
        id: u64,
        /// The mask's own paint, in page coordinates.
        shapes: Vec<MaskShape>,
        /// What the box that defined the fading drew, in page coordinates.
        ///
        /// A fading can be made from a picture (`tikzfadingfrompicture`), and
        /// then its content is DVI -- glyphs, rules -- not PostScript.  dvips
        /// takes everything between the `/BP` and `/EP` pdfmarks as the
        /// form's content, so those ops belong to the mask and not to the
        /// page.  They are already in page coordinates and are drawn without
        /// the matrix that places the shapes.
        ops: Vec<Op>,
        /// The matrix that places it, as SVG writes one.
        matrix: [f64; 6],
        /// Where it came from.
        span: SourceSpan,
    },
    /// Everything painted from here until the matching `EndGroup` is
    /// composited as one, at this opacity.  pgf defines a transparency
    /// group as a form and places it with `/SP pdfmark`; the paint inside
    /// is opaque and the group carries the alpha, so overlapping strokes
    /// do not darken where they cross.
    Group {
        /// The alpha the group is composited at.
        opacity: f64,
        /// The matrix that places it, as SVG writes one.
        matrix: [f64; 6],
        /// Where it came from.
        span: SourceSpan,
    },
    /// The group opened by the matching `Group` is over.
    EndGroup {
        /// Where it came from.
        span: SourceSpan,
    },
    /// The clip opened by the matching `Clip` is over.
    Unclip {
        /// Where it came from.
        span: SourceSpan,
    },
    /// The end of a page, and the page's size.
    ///
    /// The builder always writes one after the last op, so a scene is a
    /// sequence of terminated pages.  A scene with ops after the last break
    /// has an unterminated page, which the writer rejects.
    PageBreak {
        /// The page width.
        width: Scaled,
        /// The page height, which is the page box's height plus its depth.
        height: Scaled,
        /// Where the break came from.
        span: SourceSpan,
    },
}

impl Op {
    /// The source span this op came from.
    #[must_use]
    pub fn span(&self) -> SourceSpan {
        match self {
            Op::Rect { span, .. }
            | Op::Mask { span, .. }
            | Op::Clip { span, .. }
            | Op::Unclip { span }
            | Op::Group { span, .. }
            | Op::EndGroup { span }
            | Op::Path { span, .. }
            | Op::Text { span, .. }
            | Op::PageBreak { span, .. } => *span,
        }
    }
}

/// The paper the page box sits on.
///
/// A box list carries the page's contents, not the paper: `\vsize` and
/// `\hsize` say how big the box is, and `\hoffset`, `\voffset` and the
/// inch TeX puts everything at say where it lands.  A renderer that draws a
/// sheet needs all four numbers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Paper {
    /// The paper's width.
    pub width: Scaled,
    /// The paper's height.
    pub height: Scaled,
    /// The left edge of the page box, from the paper's left edge.
    pub x: Scaled,
    /// The top edge of the page box, from the paper's top edge.
    pub y: Scaled,
}

impl Paper {
    /// The smallest paper that holds the page: the box itself, at the origin.
    ///
    /// This is what a caller gets when it does not know the paper -- the
    /// scene's own tests, and any renderer that frames the contents rather
    /// than the sheet.
    #[must_use]
    pub fn tight(page: &VList) -> Paper {
        Paper {
            width: page.dims.width,
            height: page.dims.height.saturating_add(page.dims.depth),
            x: 0,
            y: 0,
        }
    }
}

/// The size of one page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PageSize {
    /// The page width.
    pub width: Scaled,
    /// The page height.
    pub height: Scaled,
}

/// One page of a scene: the ops up to its break, and the size the break gave.
#[derive(Clone, Copy, Debug)]
pub struct Page<'a> {
    /// The page size, or `None` when the scene ran out of ops without a
    /// break.
    pub size: Option<PageSize>,
    /// The ops of the page, without the break.
    pub ops: &'a [Op],
}

/// A page as a flat, ordered list of ops.
#[derive(Debug, Default)]
pub struct Scene {
    /// The driver's PostScript prologue, in the order it was given: the
    /// definitions a picture's program is written against.
    prologue: Vec<String>,
    fonts: Vec<Font>,
    /// Source font identifier to scene identifier, so the second page that
    /// uses cmr10 reuses the entry the first page made.
    ids: Vec<Option<FontId>>,
    ops: Vec<Op>,
    /// The document's PostScript interpreter.
    ///
    /// dvips runs one PostScript program for the whole job, so a name a
    /// page defines is still defined on the next one.  The interpreter is
    /// therefore the scene's, not the page's; only the graphics state is
    /// reset between pages.
    gs: micro_gs::Interpreter,
}

impl Scene {
    /// Walk a page box and build its scene.
    ///
    /// `fonts` is indexed by the font identifier a glyph carries; an
    /// identifier past the end of the slice falls back to the null font,
    /// which draws nothing, rather than failing the walk.
    #[must_use]
    pub fn from_page(page: &VList, fonts: &[Font]) -> Scene {
        let mut scene = Scene::default();
        scene.push_page(page, fonts);
        scene
    }

    /// Walk a page box onto a sheet of the given paper.
    #[must_use]
    pub fn from_page_on(page: &VList, fonts: &[Font], paper: Paper) -> Scene {
        let mut scene = Scene::default();
        scene.push_page_on(page, fonts, paper);
        scene
    }

    /// Add a PostScript prologue, which the next page runs before it draws.
    ///
    /// This is dvips's `tex.pro` and the rest: the names a `ps:` program
    /// calls are defined there, and without it a program that uses one of
    /// them silently draws nothing.
    pub fn prologue(&mut self, text: &str) {
        self.prologue.push(text.to_string());
    }

    /// Walk one more page onto the end of the scene.
    ///
    /// The font table is shared, so a document's pages agree on their font
    /// identifiers.
    pub fn push_page(&mut self, page: &VList, fonts: &[Font]) {
        self.push_page_on(page, fonts, Paper::tight(page));
    }

    /// Walk one more page onto a sheet of the given paper.
    ///
    /// The page box starts at `paper.x`, `paper.y`, and the break that ends
    /// the page carries the paper, so a writer draws a sheet rather than a
    /// cropped box.
    pub fn push_page_on(&mut self, page: &VList, fonts: &[Font], paper: Paper) {
        // A document says how big its paper is with `\special{papersize=}`,
        // which is what dvips reads too (the `.pro` files write it).  The
        // box knows only `\vsize`.
        let paper = match papersize(page) {
            Some((width, height)) => Paper {
                width,
                height,
                ..paper
            },
            None => paper,
        };
        // A caller that knows only where the box sits leaves the size zero,
        // and the box says how big the contents are.
        let height = page.dims.height.saturating_add(page.dims.depth);
        // dvips treats `\special{!...}` as preamble: it runs before the
        // page's marks wherever it sits.  Running one in place put a driver
        // procedure's `def` after the box that called it -- a fading's
        // `pgfe` at line 16199 against its own `/BP pdfmark` at 67.
        {
            let mut hoisted = Vec::new();
            prologues(&page.list, &mut hoisted);
            self.prologue.extend(hoisted);
        }
        let paper = Paper {
            width: if paper.width > 0 {
                paper.width
            } else {
                page.dims.width
            },
            height: if paper.height > 0 {
                paper.height
            } else {
                height
            },
            ..paper
        };
        {
            let prologue = std::mem::take(&mut self.prologue);
            let mut gs = std::mem::take(&mut self.gs);
            gs.new_page(micro_gs::Point { x: paper.x, y: paper.y });
            let mut walk = Walk {
                scene: self,
                sources: fonts,
                run: None,
                gs,
                masks: 0,
                form_ops: Vec::new(),
            };
            for text in &prologue {
                let Walk { gs, scene, masks, form_ops, .. } = &mut walk;
                let page = Point { x: gs.page().x, y: gs.page().y };
                let mut sink = PathSink {
                    ops: &mut scene.ops,
                    masks,
                    form_ops,
                    page,
                };
                gs.prologue(text, &mut sink);
            }
            if !prologue.is_empty() {
                // `@start` is what dvips's page begins with; it leaves the
                // resolution and the magnification for `normalscale`.
                let Walk { gs, scene, masks, form_ops, .. } = &mut walk;
                let page = Point { x: gs.page().x, y: gs.page().y };
                let mut sink = PathSink {
                    ops: &mut scene.ops,
                    masks,
                    form_ops,
                    page,
                };
                gs.prologue("TeXDict begin 0 0 1000 72 72 () @start clear 0 0 moveto", &mut sink);
            }
            walk.vlist(&page.list, page.dims, paper.x, paper.y, page.setting);
            walk.flush();
            // The interpreter is the document's, and the prologue is
            // replayed so that a page which hoisted a later driver special
            // sees its definitions.
            let Walk { gs, .. } = walk;
            self.gs = gs;
            self.prologue = prologue;
        }
        self.ops.push(Op::PageBreak {
            width: paper.width,
            height: paper.height,
            span: SourceSpan::SYNTHETIC,
        });
    }

    /// The ops, in order.
    #[must_use]
    pub fn ops(&self) -> &[Op] {
        &self.ops
    }

    /// The fonts the scene refers to, in the order they were first used.
    #[must_use]
    pub fn fonts(&self) -> &[Font] {
        &self.fonts
    }

    /// One font, if the identifier is in range.
    #[must_use]
    pub fn font(&self, id: FontId) -> Option<&Font> {
        self.fonts.get(id.0 as usize)
    }

    /// Append an op.  A caller that builds a scene by hand must end it with a
    /// [`Op::PageBreak`].
    pub fn push(&mut self, op: Op) {
        self.ops.push(op);
    }

    /// Enter a font and return the identifier the ops use.
    ///
    /// [`Scene::push_page`] does this on first use; a caller that builds a
    /// scene by hand needs it to name a font at all.
    pub fn add_font(&mut self, font: Font) -> FontId {
        let id = FontId(u16::try_from(self.fonts.len()).unwrap_or(u16::MAX));
        self.fonts.push(font);
        id
    }

    /// The pages, split at their breaks.
    #[must_use]
    pub fn pages(&self) -> Pages<'_> {
        Pages {
            ops: &self.ops,
            done: false,
        }
    }
}

/// The pages of a scene, in order.
#[derive(Clone, Debug)]
pub struct Pages<'a> {
    ops: &'a [Op],
    done: bool,
}

impl<'a> Iterator for Pages<'a> {
    type Item = Page<'a>;

    fn next(&mut self) -> Option<Page<'a>> {
        if self.done || self.ops.is_empty() {
            return None;
        }
        let mut split = None;
        for (at, op) in self.ops.iter().enumerate() {
            if let Op::PageBreak { width, height, .. } = op {
                split = Some((
                    at,
                    PageSize {
                        width: *width,
                        height: *height,
                    },
                ));
                break;
            }
        }
        match split {
            Some((at, size)) => {
                let page = Page {
                    size: Some(size),
                    ops: &self.ops[..at],
                };
                self.ops = &self.ops[at + 1..];
                Some(page)
            }
            None => {
                self.done = true;
                Some(Page {
                    size: None,
                    ops: self.ops,
                })
            }
        }
    }
}

/// A text run being collected.  Glyphs of one font on one baseline are one op,
/// which is what makes a word one element in the output.
struct Run {
    x: Scaled,
    y: Scaled,
    font: FontId,
    width: i64,
    glyphs: Vec<PlacedGlyph>,
    matrix: Option<[f64; 6]>,
    colour: Colour,
    opacity: f64,
}

/// The walk: the scene being built, the source font table, and the run.
/// The paper a page box declares, from `\special{papersize=<w>pt,<h>pt}`.
fn papersize(page: &VList) -> Option<(Scaled, Scaled)> {
    // The special sits at the top of the page, but a page built by an output
    // routine can hold it one box down, so the walk looks through boxes too.
    fn find(nodes: &[Node]) -> Option<(Scaled, Scaled)> {
        for node in nodes {
            match node {
                Node::Special(special) => {
                    let Ok(text) = std::str::from_utf8(&special.text) else {
                        continue;
                    };
                    let Some(rest) = text.strip_prefix("papersize=") else {
                        continue;
                    };
                    let Some((width, height)) = rest.split_once(',') else {
                        continue;
                    };
                    if let (Some(width), Some(height)) = (parse_pt(width), parse_pt(height)) {
                        return Some((width, height));
                    }
                }
                Node::HList(b) => {
                    if let Some(found) = find(&b.list) {
                        return Some(found);
                    }
                }
                Node::VList(b) => {
                    if let Some(found) = find(&b.list) {
                        return Some(found);
                    }
                }
                Node::Ins(i) => {
                    if let Some(found) = find(&i.list) {
                        return Some(found);
                    }
                }
                Node::Adjust(list) => {
                    if let Some(found) = find(list) {
                        return Some(found);
                    }
                }
                Node::Discretionary(d) => {
                    for list in [&d.pre, &d.post, &d.replace] {
                        if let Some(found) = find(list) {
                            return Some(found);
                        }
                    }
                }
                _ => {}
            }
        }
        None
    }
    for node in &page.list {
        let Node::Special(special) = node else {
            if let Some(found) = match node {
                Node::HList(b) => find(&b.list),
                Node::VList(b) => find(&b.list),
                _ => None,
            } {
                return Some(found);
            }
            continue;
        };
        let Ok(text) = std::str::from_utf8(&special.text) else {
            continue;
        };
        let Some(rest) = text.strip_prefix("papersize=") else {
            continue;
        };
        let Some((width, height)) = rest.split_once(',') else {
            continue;
        };
        if let (Some(width), Some(height)) = (parse_pt(width), parse_pt(height)) {
            return Some((width, height));
        }
    }
    None
}

/// A `12.34pt` number as scaled points, the way `\special` writes one.
///
/// The fraction is read as an integer over a power of ten and scaled once,
/// not digit by digit: taking a tenth of 65536 at each step loses the
/// remainder, and `614.295pt` -- a letter page -- came out seven scaled
/// points short, which is seven hundredths of a point.
fn parse_pt(text: &str) -> Option<Scaled> {
    let number = text.trim().strip_suffix("pt")?;
    let (negative, number) = match number.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, number.strip_prefix('+').unwrap_or(number)),
    };
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    let whole: i64 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    if !fraction.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    let digits: i64 = if fraction.is_empty() {
        0
    } else {
        fraction.parse().ok()?
    };
    let denominator = 10i64.checked_pow(u32::try_from(fraction.len()).ok()?)?;
    // One point is 65536 scaled points, so the fraction is that many times
    // `digits / denominator`, rounded to the nearest one.
    let value = whole
        .checked_mul(65_536)?
        .checked_add((digits.checked_mul(65_536)? + denominator / 2) / denominator)?;
    Scaled::try_from(if negative { -value } else { value }).ok()
}

/// Where micro-gs's paths go: straight into the scene's op list.
struct PathSink<'a> {
    ops: &'a mut Vec<Op>,
    masks: &'a mut u64,
    /// The box of the fading being defined, which the mask takes.
    form_ops: &'a mut Vec<Op>,
    /// Where the DVI origin sits on the paper, so a box drawn in page
    /// coordinates can be read in the form's.
    page: Point,
}

impl micro_gs::Sink for PathSink<'_> {
    fn clip(&mut self, path: micro_gs::Path, even_odd: bool) {
        self.ops.push(Op::Clip {
            start: Point {
                x: path.start.x,
                y: path.start.y,
            },
            segments: path.segments.iter().map(segment).collect(),
            even_odd,
            span: SourceSpan::SYNTHETIC,
        });
    }

    fn mask(&mut self, paths: Vec<micro_gs::Path>, matrix: [f64; 6]) -> Option<u64> {
        *self.masks += 1;
        let id = *self.masks;
        // The box's drawing is in page coordinates, like the shapes, and the
        // matrix that places the mask expects the form's own space.
        let (dx, dy) = (self.page.x, self.page.y);
        let ops: Vec<Op> = std::mem::take(self.form_ops)
            .into_iter()
            .map(|op| in_form(op, dx, dy))
            .collect();
        self.ops.push(Op::Mask {
            id,
            shapes: paths.iter().map(mask_shape).collect(),
            ops,
            matrix,
            span: SourceSpan::SYNTHETIC,
        });
        Some(id)
    }

    fn unclip(&mut self) {
        self.ops.push(Op::Unclip {
            span: SourceSpan::SYNTHETIC,
        });
    }

    fn group(&mut self, opacity: f64, matrix: [f64; 6]) {
        self.ops.push(Op::Group {
            opacity,
            matrix,
            span: SourceSpan::SYNTHETIC,
        });
    }

    fn end_group(&mut self) {
        self.ops.push(Op::EndGroup {
            span: SourceSpan::SYNTHETIC,
        });
    }

    fn path(&mut self, path: micro_gs::Path) {
        self.ops.push(Op::Path {
            start: Point {
                x: path.start.x,
                y: path.start.y,
            },
            segments: path.segments.iter().map(segment).collect(),
            paint: match path.paint {
                micro_gs::Paint::Fill => Paint::Fill,
                micro_gs::Paint::Eofill => Paint::Eofill,
                micro_gs::Paint::Stroke => Paint::Stroke,
            },
            colour: paint_of(path.colour),
            width: path.width,
            dash: path.dash.clone(),
            join: path.join,
            cap: path.cap,
            miter: path.miter,
            shading: path.shading.as_ref().map(shading_of),
            tiling: path.tiling.as_ref().map(tiling_of),
            blend: path.blend.clone(),
            mask: path.mask,

            opacity: path.opacity,
            span: SourceSpan::SYNTHETIC,
        });
    }
}

/// Split dvips's `llx=72` parameters off a `ps:` special's program.
///
/// dvips reads the key/value pairs out of the special's text and hands the
/// numbers to the prologue; what is left is the program.  Only plain numbers
/// are taken (`hsize=10cm` is dvips's unit syntax and is left alone), and a
/// `psfile=` the engine cannot read stays in the program, where it is
/// recorded as a name nothing answered.
fn special_parameters(text: &str) -> (Vec<(&str, f64)>, String) {
    const NAMES: [&str; 14] = [
        "llx", "lly", "urx", "ury", "hsize", "vsize", "hoffset", "voffset", "hscale", "vscale",
        "angle", "clip", "rwi", "rhi",
    ];
    let mut params = Vec::new();
    let mut program = String::new();
    for token in text.split_whitespace() {
        let mut taken = false;
        if let Some((name, value)) = token.split_once('=') {
            let key = name.to_ascii_lowercase();
            if NAMES.contains(&key.as_str()) {
                if let Ok(number) = value.parse::<f64>() {
                    params.push((name, number));
                    taken = true;
                }
            }
        }
        if !taken {
            if !program.is_empty() {
                program.push(' ');
            }
            program.push_str(token);
        }
    }
    (params, program)
}

/// A drawing op the fading's box left, read in the form's own space.
///
/// The ops come from the walker in page coordinates and the mask's matrix
/// places the form's space, so the page's own offset is taken out -- the same
/// shift `mask_form` makes for the shapes.
fn in_form(op: Op, dx: i32, dy: i32) -> Op {
    let (bx, by) = (f64::from(dx) / micro_gs::SP_PER_BP, f64::from(dy) / micro_gs::SP_PER_BP);
    // A run placed by a matrix carries the page's offset in the matrix's
    // translation; the glyph offsets inside it are local and do not move.
    let moved = |m: [f64; 6]| [m[0], m[1], m[2], m[3], m[4] - bx, m[5] - by];
    match op {
        Op::Text {
            x,
            y,
            font,
            width,
            glyphs,
            matrix,
            colour,
            opacity,
            span,
        } => {
            let (x, y) = match matrix {
                Some(m) => (x, y),
                None => (x.saturating_sub(dx), y.saturating_sub(dy)),
            };
            Op::Text {
                x,
                y,
                font,
                width,
                glyphs,
                matrix: matrix.map(moved),
                colour,
                opacity,
                span,
            }
        }
        Op::Rect {
            x,
            y,
            width,
            height,
            colour,
            turn,
            opacity,
            span,
        } => {
            let (x, y) = match turn {
                Some(_) => (x, y),
                None => (x.saturating_sub(dx), y.saturating_sub(dy)),
            };
            Op::Rect {
                x,
                y,
                width,
                height,
                colour,
                turn: turn.map(moved),
                opacity,
                span,
            }
        }
        other => other,
    }
}

/// One path of a transparency mask.
fn mask_shape(path: &micro_gs::Path) -> MaskShape {
    MaskShape {
        start: Point { x: path.start.x, y: path.start.y },
        segments: path.segments.iter().map(segment).collect(),
        paint: match path.paint {
            micro_gs::Paint::Fill => Paint::Fill,
            micro_gs::Paint::Eofill => Paint::Eofill,
            micro_gs::Paint::Stroke => Paint::Stroke,
        },
        colour: paint_of(path.colour),
        width: path.width,
        join: path.join,
        miter: path.miter,
        shading: path.shading.as_ref().map(shading_of),
    }
}

/// A tiling pattern in the scene's own terms.
fn tiling_of(tiling: &micro_gs::Tiling) -> Tiling {
    let point = |x: f64, y: f64| Point {
        x: (x * micro_gs::SP_PER_BP).round() as Scaled,
        y: (y * micro_gs::SP_PER_BP).round() as Scaled,
    };
    Tiling {
        bbox: [
            point(tiling.bbox[0], tiling.bbox[1]),
            point(tiling.bbox[2], tiling.bbox[3]),
        ],
        matrix: tiling.matrix,
        xstep: (tiling.xstep * micro_gs::SP_PER_BP).round() as Scaled,
        ystep: (tiling.ystep * micro_gs::SP_PER_BP).round() as Scaled,
        tile: tiling
            .tile
            .iter()
            .map(|path| TileShape {
                start: Point {
                    x: path.start.x,
                    y: path.start.y,
                },
                segments: path.segments.iter().map(segment).collect(),
                paint: match path.paint {
                    micro_gs::Paint::Fill => Paint::Fill,
                    micro_gs::Paint::Eofill => Paint::Eofill,
                    micro_gs::Paint::Stroke => Paint::Stroke,
                },
                colour: paint_of(path.colour),
                width: path.width,
                join: path.join,
                miter: path.miter,
                opacity: path.opacity,
            })
            .collect(),
    }
}

/// A gradient in the scene's own terms.
fn shading_of(shading: &micro_gs::Shading) -> Shading {
    let stops = |stops: &[(f64, micro_gs::Colour)]| {
        stops
            .iter()
            .map(|(at, colour)| (*at, paint_of(*colour)))
            .collect::<Vec<_>>()
    };
    match shading {
        micro_gs::Shading::Linear { from, to, stops: at } => Shading::Linear {
            from: Point { x: from.x, y: from.y },
            to: Point { x: to.x, y: to.y },
            stops: stops(at),
        },
        micro_gs::Shading::Radial {
            from,
            from_radius,
            to,
            to_radius,
            stops: at,
        } => Shading::Radial {
            from: Point { x: from.x, y: from.y },
            from_radius: *from_radius as Scaled,
            to: Point { x: to.x, y: to.y },
            to_radius: *to_radius as Scaled,
            stops: stops(at),
        },
    }
}

/// The scene's colour for the program's.
fn paint_of(colour: micro_gs::Colour) -> Colour {
    match colour {
        micro_gs::Colour::Gray(g) => Colour::Gray(g),
        micro_gs::Colour::Rgb(r, g, b) => Colour::Rgb(r, g, b),
    }
}

fn segment(s: &micro_gs::Segment) -> Segment {
    match s {
        micro_gs::Segment::Move(p) => Segment::Move(Point { x: p.x, y: p.y }),
        micro_gs::Segment::Line(p) => Segment::Line(Point { x: p.x, y: p.y }),
        micro_gs::Segment::Cubic {
            control1,
            control2,
            to,
        } => Segment::Cubic {
            control1: Point {
                x: control1.x,
                y: control1.y,
            },
            control2: Point {
                x: control2.x,
                y: control2.y,
            },
            to: Point { x: to.x, y: to.y },
        },
        micro_gs::Segment::Close => Segment::Close,
    }
}

struct Walk<'a> {
    scene: &'a mut Scene,
    sources: &'a [Font],
    run: Option<Run>,
    /// pgf's `ps:` programs, which draw the figures the box list only
    /// reserves room for.
    gs: micro_gs::Interpreter,
    /// How many transparency masks the page has drawn.
    masks: u64,
    /// What the fading box being defined has drawn so far.
    ///
    /// A fading can be made from a picture, and then its content is DVI:
    /// dvips takes everything between the `/BP` and `/EP` pdfmarks as the
    /// form, so those ops are the mask's, not the page's.
    form_ops: Vec<Op>,
}

impl Walk<'_> {
    /// The scene identifier of a font, assigned on first use.
    fn font_id(&mut self, id: u16) -> FontId {
        let at = id as usize;
        if let Some(Some(found)) = self.scene.ids.get(at) {
            return *found;
        }
        if self.scene.ids.len() <= at {
            self.scene.ids.resize(at + 1, None);
        }
        let font = self.sources.get(at).cloned().unwrap_or_default();
        let found = self.scene.add_font(font);
        self.scene.ids[at] = Some(found);
        found
    }

    /// A character at the cursor, mapped when a picture frame is open.
    ///
    /// Inside a `pgfo` frame pgf puts a glyph at the current DVI point and
    /// moves it with the picture's transformation, so the run is broken
    /// there and each glyph is placed where the transformation sends it.
    fn text_at(&mut self, font: FontId, code: u32, advance: Scaled, x: Scaled, y: Scaled) {
        if !self.gs.in_picture() {
            self.glyph(font, code, advance, x, y);
            return;
        }
        // The program's own coordinates, and the matrix that places them:
        // what dvips's `moveto` + `show` under the CTM means.  The local y
        // is the program's (up) and the scene's is down, so it is negated.
        let (local, matrix) = self.gs.text_place(micro_gs::Point { x, y });
        let keep = self.run.as_ref().map(|run| run.matrix) == Some(Some(matrix));
        if !keep {
            self.flush();
        }
        self.stack_glyph(font, code, advance, local.x, local.y, Some(matrix));
    }

    /// A glyph at the cursor, extending the run when it continues.
    fn glyph(&mut self, font: FontId, code: u32, advance: Scaled, x: Scaled, y: Scaled) {
        self.stack_glyph(font, code, advance, x, y, None);
    }

    /// One glyph of a run, starting a new run when the place or the
    /// transformation changes.
    fn stack_glyph(
        &mut self,
        font: FontId,
        code: u32,
        advance: Scaled,
        x: Scaled,
        y: Scaled,
        matrix: Option<[f64; 6]>,
    ) {
        // A run is a sequence of glyphs each where the last one ended.  A
        // kern between two of them means the next glyph is not at
        // `x + advance`, and the run has to break there or the kerning of
        // a formula is lost.
        let (program_colour, opacity) = self.gs.current_paint();
        let colour = paint_of(program_colour);
        let continues = matches!(
            &self.run,
            Some(run) if run.font == font
                && run.y == y
                && run.matrix == matrix
                && run.colour == colour
                && run.opacity == opacity
                && run.x.saturating_add(prelum_box::clamp(run.width)) == x
        );
        if continues {
            if let Some(run) = &mut self.run {
                run.glyphs.push(PlacedGlyph { code, advance });
                run.width += i64::from(advance);
            }
        } else {
            self.flush();
            self.run = Some(Run {
                x,
                y,
                font,
                width: i64::from(advance),
                glyphs: vec![PlacedGlyph { code, advance }],
                matrix,
                colour,
                opacity,
            });
        }
    }

    /// Where a drawing op belongs: the page, or the fading box being defined.
    ///
    /// dvips takes everything drawn between the `/BP` and `/EP` pdfmarks as
    /// the form's content, so a fading made from a picture keeps its box's
    /// glyphs and rules in the mask instead of putting them on the page.
    fn emit(&mut self, op: Op) {
        if self.gs.defining_mask() {
            self.form_ops.push(op);
        } else {
            self.scene.ops.push(op);
        }
    }

    /// Close the pending run, if any.
    fn flush(&mut self) {
        let Some(run) = self.run.take() else {
            return;
        };
        if run.glyphs.is_empty() {
            return;
        }
        self.emit(Op::Text {
            x: run.x,
            y: run.y,
            font: run.font,
            width: prelum_box::clamp(run.width),
            glyphs: run.glyphs,
            matrix: run.matrix,
            colour: run.colour,
            opacity: run.opacity,
            span: SourceSpan::SYNTHETIC,
        });
    }

    /// Draw the copies a leader stands for (tex.web:22070), the same way the
    /// DVI writer does: the glue's final width is the room they fill, and the
    /// kind says where the leftover goes.
    fn leader_copies(&mut self, l: &Leaders, x: Scaled, y: Scaled, room: Scaled, horizontal: bool) {
        let step = if horizontal {
            l.leader.dims().width
        } else {
            let d = l.leader.dims();
            d.height.saturating_add(d.depth)
        };
        // A pattern with no size would repeat forever.
        if step <= 0 || room <= 0 {
            return;
        }
        // TeX adds ten units to the room to compensate for the rounding of
        // the glue and takes them off again at the end (tex.web:12470); a
        // centred pattern is placed from `leftover/2` of *that*, which is a
        // few scaled points away from centring the room itself.
        let space = room.saturating_add(10);
        let count = (space / step).max(0);
        if count == 0 {
            return;
        }
        let leftover = space.saturating_sub(count.saturating_mul(step));
        let (first, spacing) = match l.kind {
            LeaderKind::Normal => (0, step),
            LeaderKind::Centered => (leftover / 2, step),
            LeaderKind::Expanded => {
                if count == 1 {
                    (0, step)
                } else {
                    (0, step.saturating_add(leftover / (count - 1)))
                }
            }
        };
        for i in 0..count {
            let at = first.saturating_add(spacing.saturating_mul(i));
            self.leader_copy(&l.leader, x, y, at, horizontal);
        }
    }

    /// One copy of the pattern, placed |at| from the start of the glue.
    fn leader_copy(&mut self, leader: &Node, x: Scaled, y: Scaled, at: Scaled, horizontal: bool) {
        match leader {
            Node::HList(b) => {
                let left = if horizontal { x.saturating_add(at) } else { x };
                let baseline = if horizontal {
                    y.saturating_add(b.shift)
                } else {
                    y.saturating_add(b.dims.height)
                };
                self.hlist(&b.list, b.dims, left, baseline, b.setting);
            }
            Node::VList(b) => {
                let left = if horizontal { x.saturating_add(at) } else { x };
                let top = if horizontal {
                    y.saturating_sub(b.dims.height)
                } else {
                    y.saturating_add(at)
                };
                self.vlist(&b.list, b.dims, left, top, b.setting);
            }
            Node::Rule(r) => {
                let inside = leader.dims();
                if horizontal {
                    self.rule_h(r, inside, x.saturating_add(at), y);
                } else {
                    self.rule_v(r, inside, x, y.saturating_add(at));
                }
            }
            _ => {}
        }
    }

    /// A rule's rectangle, placed where the open frame sends it.
    ///
    /// A rule is shipped in the DVI like a glyph, and dvips draws it under
    /// whatever frame is open, so a `\vrule` inside a node moves with the
    /// node's picture instead of sitting at its DVI point.  The frame also
    /// decides the colour: pgf leaves the text's colour current, and a rule
    /// takes it.
    fn rule_rect(&mut self, x: Scaled, y: Scaled, width: Scaled, height: Scaled) {
        if !self.gs.in_picture() {
            let (colour, opacity) = self.gs.current_paint();
            self.emit(Op::Rect {
                x,
                y,
                width,
                height,
                colour: paint_of(colour),
                turn: None,
                opacity,
                span: SourceSpan::SYNTHETIC,
            });
            return;
        }
        let corner = |x: Scaled, y: Scaled| {
            let (local, m) = self.gs.text_place(micro_gs::Point { x, y });
            let (lx, ly) = (
                f64::from(local.x) / micro_gs::SP_PER_BP,
                f64::from(local.y) / micro_gs::SP_PER_BP,
            );
            Point {
                x: ((m[4] + m[0] * lx + m[2] * ly) * micro_gs::SP_PER_BP).round() as Scaled,
                y: ((m[5] + m[1] * lx + m[3] * ly) * micro_gs::SP_PER_BP).round() as Scaled,
            }
        };
        let start = corner(x, y);
        let across = corner(x.saturating_add(width), y);
        let behind = corner(x, y.saturating_add(height));
        let (colour, opacity) = self.gs.current_paint();
        // A translated or flipped frame keeps the rule axis-aligned and it is
        // written as it stands; a turned one keeps its own box and hands the
        // writer the frame's matrix, so a turned rule is still a `<rect>`.
        let mut placed = (
            start.x.min(behind.x),
            start.y.min(across.y),
            (across.x - start.x).abs(),
            (behind.y - start.y).abs(),
        );
        let mut turn = None;
        if start.y != across.y || start.x != behind.x {
            let (local, m) = self.gs.text_place(micro_gs::Point { x, y });
            let (lx, ly) = (
                f64::from(local.x) / micro_gs::SP_PER_BP,
                f64::from(local.y) / micro_gs::SP_PER_BP,
            );
            placed = (0, 0, width, height);
            turn = Some([
                m[0],
                m[1],
                m[2],
                m[3],
                m[4] + m[0] * lx + m[2] * ly,
                m[5] + m[1] * lx + m[3] * ly,
            ]);
        }
        self.emit(Op::Rect {
            x: placed.0,
            y: placed.1,
            width: placed.2,
            height: placed.3,
            colour: paint_of(colour),
            turn,
            opacity,
            span: SourceSpan::SYNTHETIC,
        });
    }

    /// A rule in a horizontal list: its ink straddles the baseline.
    ///
    /// An empty rule is not drawn at all: tex.web:12425 says
    /// `if (rule_ht>0)and(rule_wd>0)`, "we don't output empty rules", and a
    /// box can hold one -- `\pgfuseimage`'s placeholder for a missing file
    /// has rules whose dimensions are one past `\maxdimen`, and drawing
    /// them puts a rectangle 224 inches wide on the page.
    fn rule_h(
        &mut self,
        rule: &prelum_box::Rule,
        inside: prelum_box::Dimensions,
        x: Scaled,
        baseline: Scaled,
    ) {
        let dims = prelum_box::resolve_rule(rule.dims, inside);
        if dims.width <= 0 || dims.height.saturating_add(dims.depth) <= 0 {
            return;
        }
        self.rule_rect(
            x,
            baseline.saturating_sub(dims.height),
            dims.width,
            dims.height.saturating_add(dims.depth),
        );
    }

    /// A rule in a vertical list: it hangs from the cursor.
    fn rule_v(
        &mut self,
        rule: &prelum_box::Rule,
        inside: prelum_box::Dimensions,
        x: Scaled,
        top: Scaled,
    ) {
        let dims = prelum_box::resolve_rule(rule.dims, inside);
        if dims.width <= 0 || dims.height.saturating_add(dims.depth) <= 0 {
            return;
        }
        self.rule_rect(
            x,
            top,
            dims.width,
            dims.height.saturating_add(dims.depth),
        );
    }

    /// A horizontal list: the cursor moves right, the baseline stays put.
    /// A `ps:` special: a fragment of pgf's PostScript program.
    ///
    /// `ps:` and `ps::` carry the same program; the second colon only asks
    /// the driver to write it at once, and the scene has no deferred output.
    /// The special sits at the page point the walk has reached, which is
    /// where `pgfo` puts the picture's origin.
    fn special(&mut self, s: &prelum_box::Special, x: Scaled, y: Scaled) {
        let Ok(text) = std::str::from_utf8(&s.text) else {
            return;
        };
        // The driver's colours are separate specials, and pgf sets them
        // around the drawing rather than inside it.
        if self.gs.colour(text) {
            return;
        }
        // `\special{! ...}` is the driver's PostScript prologue: the
        // procedures pgf draws arrows and shadings with.  They are only
        // definitions, so feeding them costs nothing until something calls
        // one.
        if s.text.starts_with(b"!") {
            // Already run as preamble in `from_page`.
            return;
        }
        if let Some(program) = s.text.strip_prefix(b"!") {
            let Ok(program) = std::str::from_utf8(program) else {
                return;
            };
            let at = micro_gs::Point { x, y };
            let Walk { gs, scene, masks, form_ops, .. } = self;
            let page = Point { x: gs.page().x, y: gs.page().y };
            let mut sink = PathSink {
                ops: &mut scene.ops,
                masks,
                form_ops,
                page,
            };
            gs.feed(program, at, &mut sink);
            return;
        }
        let Some(rest) = s.text.strip_prefix(b"ps:") else {
            return;
        };
        // `ps:` takes the drawing position from the DVI cursor and gives it
        // back afterwards; `ps::` continues from wherever the last one left
        // it, and only its `[begin]` marker moves.  That marker is the
        // driver's, not the language's, so it is read and dropped.
        let (rest, moves) = match rest.strip_prefix(b":") {
            Some(text) => (text, false),
            None => (rest, true),
        };
        let mut rest = rest;
        let mut moves = moves;
        for marker in [&b"[begin]"[..], &b"[nobreak]"[..], &b"[end]"[..]] {
            if let Some(after) = rest.strip_prefix(marker) {
                moves |= marker != b"[end]";
                rest = after;
                break;
            }
        }
        let Ok(text) = std::str::from_utf8(rest) else {
            return;
        };
        let at = micro_gs::Point { x, y };
        let (params, program) = special_parameters(text);
        let Walk { gs, scene, masks, form_ops, .. } = self;
        let page = Point { x: gs.page().x, y: gs.page().y };
        let mut sink = PathSink {
            ops: &mut scene.ops,
            masks,
            form_ops,
            page,
        };
        if moves {
            gs.move_to(at);
        }
        for (name, value) in params {
            gs.special_param(name, value);
        }
        gs.feed(&program, at, &mut sink);
    }

    fn hlist(
        &mut self,
        list: &[Node],
        inside: prelum_box::Dimensions,
        x: Scaled,
        baseline: Scaled,
        setting: GlueSetting,
    ) {
        let mut x = x;
        // The glue of a list is rounded as a running total (tex.web:12439).
        let mut running = prelum_box::Running::default();
        for node in list {
            match node {
                Node::Glyph(g) => {
                    let font = self.font_id(g.font);
                    self.text_at(font, g.ch, g.dims.width, x, baseline);
                    x = x.saturating_add(g.dims.width);
                }
                // A ligature is one glyph: the scene draws the character it
                // became, not the characters it replaced.
                Node::Ligature(l) => {
                    let font = self.font_id(l.font);
                    self.text_at(font, l.ch, l.dims.width, x, baseline);
                    x = x.saturating_add(l.dims.width);
                }
                Node::HList(b) => {
                    self.flush();
                    // A positive shift moves the box down (tex.web:21035).
                    self.hlist(&b.list, b.dims, x, baseline.saturating_add(b.shift), b.setting);
                    x = x.saturating_add(b.dims.width);
                }
                Node::VList(b) => {
                    self.flush();
                    self.vlist(
                        &b.list,
                        b.dims,
                        x,
                        baseline
                            .saturating_add(b.shift)
                            .saturating_sub(b.dims.height),
                        b.setting,
                    );
                    x = x.saturating_add(b.dims.width);
                }
                Node::Rule(r) => {
                    self.flush();
                    self.rule_h(r, inside, x, baseline);
                    x = x.saturating_add(r.dims.width);
                }
                Node::Glue(g) => {
                    self.flush();
                    x = x.saturating_add(setting.advance(*g, &mut running));
                }
                Node::Leaders(l) => {
                    self.flush();
                    let room = setting.advance(l.glue, &mut running);
                    self.leader_copies(l, x, baseline, room, true);
                    x = x.saturating_add(room);
                }
                Node::Kern(w) => {
                    self.flush();
                    x = x.saturating_add(*w);
                }
                // A formula's boundary takes `\mathsurround`'s room
                // (tex.web:12401) and draws nothing.
                Node::Math(m) => {
                    self.flush();
                    x = x.saturating_add(m.width);
                }
                Node::Penalty(_) => {}
                // An insertion takes no room in the list that holds it: its
                // material belongs to \box<n>, which the page builder fills.
                Node::Ins(_)
                | Node::Mark(_)
                | Node::Write(_)
                | Node::Adjust(_)
                | Node::SavePos
                | Node::Tag(_) => {}
                // A `ps:` special is a piece of pgf's PostScript program; the
                // ink it draws is not in the box list at all.
                Node::Special(s) => {
                    self.flush();
                    self.special(s, x, baseline);
                }
                Node::Discretionary(d) => {
                    self.flush();
                    let width = prelum_box::HList::natural(&d.replace).width;
                    self.hlist(&d.replace, inside, x, baseline, setting);
                    x = x.saturating_add(width);
                }
            }
        }
    }

    /// A vertical list: the cursor moves down from the top.
    fn vlist(
        &mut self,
        list: &[Node],
        inside: prelum_box::Dimensions,
        x: Scaled,
        top: Scaled,
        setting: GlueSetting,
    ) {
        let mut y = top;
        let mut running = prelum_box::Running::default();
        for node in list {
            match node {
                Node::HList(b) => {
                    self.flush();
                    self.hlist(
                        &b.list,
                        b.dims,
                        x.saturating_add(b.shift),
                        y.saturating_add(b.dims.height),
                        b.setting,
                    );
                    y = y.saturating_add(b.dims.height).saturating_add(b.dims.depth);
                }
                Node::VList(b) => {
                    self.flush();
                    self.vlist(&b.list, b.dims, x.saturating_add(b.shift), y, b.setting);
                    y = y.saturating_add(b.dims.height).saturating_add(b.dims.depth);
                }
                Node::Rule(r) => {
                    self.flush();
                    self.rule_v(r, inside, x, y);
                    y = y.saturating_add(r.dims.height).saturating_add(r.dims.depth);
                }
                Node::Glue(g) => {
                    self.flush();
                    y = y.saturating_add(setting.advance(*g, &mut running));
                }
                Node::Leaders(l) => {
                    self.flush();
                    let room = setting.advance(l.glue, &mut running);
                    self.leader_copies(l, x, y, room, false);
                    y = y.saturating_add(room);
                }
                Node::Kern(w) => {
                    self.flush();
                    y = y.saturating_add(*w);
                }
                Node::Penalty(_)
                | Node::Glyph(_)
                | Node::Ligature(_)
                | Node::Ins(_)
                | Node::Special(_)
                | Node::Write(_)
                | Node::Mark(_)
                | Node::Adjust(_)
                | Node::SavePos
                | Node::Tag(_)
                | Node::Math(_) => {}
                Node::Discretionary(d) => {
                    self.flush();
                    let height = prelum_box::VList::natural(&d.replace, Scaled::MAX).height;
                    self.vlist(&d.replace, inside, x, y, setting);
                    y = y.saturating_add(height);
                }
            }
        }
    }
}

/// Every `\special{!...}` under `list`, in document order.
fn prologues(list: &[Node], out: &mut Vec<String>) {
    for node in list {
        match node {
            Node::Special(special) => {
                if let Some(text) = special.text.strip_prefix(b"!") {
                    if let Ok(text) = std::str::from_utf8(text) {
                        out.push(text.to_string());
                    }
                }
            }
            Node::HList(b) => prologues(&b.list, out),
            Node::VList(b) => prologues(&b.list, out),
            Node::Ins(b) => prologues(&b.list, out),
            _ => {}
        }
    }
}
