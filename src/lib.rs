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

use prelum_box::pdf_whatsit::{self, ColorStackCommand, LiteralMode, PdfWhat};

mod internal_image;
use prelum_box::{Dimensions, GlueSetting, HList, LeaderKind, Leaders, Node, Scaled, VList};
pub use prelum_input::{Digest, SourceSpan};

mod codec;
mod patch;

pub use codec::DecodeError;
pub use patch::{OpId, OpPatch, PageContent, PageMemo, PagePatch, Patch, PatchError, SceneHeader};

/// The identity of a font inside one scene: an index into [`Scene::fonts`].
///
/// Font identifiers are dense and assigned on first use, so a scene with one
/// font has exactly one entry even when the page used it for every glyph.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub struct FontId(pub u16);

/// How a glyph's [`PlacedGlyph::code`] is read.
///
/// A TFM code is a slot in the font's encoding; an OpenType glyph id is the
/// glyph the cmap chose.  The scene carries which one a font uses so a writer
/// never has to guess (docs/12 7.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum CodeSpace {
    /// A TFM code, as `pdftex` sets and as the DVI writer writes.
    #[default]
    Tex,
    /// A glyph id, as `xetex` sets from an OpenType font.
    GlyphId,
}

/// A font the scene refers to.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Font {
    /// The metric file's name, which is what the writer puts in `font-family`.
    pub name: Box<[u8]>,
    /// The size the font was loaded at, in scaled points.
    pub size: Scaled,
    /// How far each glyph is shifted right inside its box (a letterspaced
    /// font's half-space); zero for an ordinary font.
    pub shift: Scaled,
}

impl Default for Font {
    /// The font a glyph refers to when the caller supplied none: the null
    /// font, which draws nothing.
    fn default() -> Self {
        Font {
            name: b"nullfont".to_vec().into_boxed_slice(),
            size: 0,
            shift: 0,
        }
    }
}

/// One glyph of a text run: the code, the advance it took, and any offset a
/// shaper gave it.
///
/// The advance is resolved: it is the width the layout gave the glyph, after
/// any ligature or kern.  Nothing downstream measures a font.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct PlacedGlyph {
    /// The code in the font: a TFM code, or a glyph id, as the font's
    /// [`CodeSpace`] says.
    pub code: u32,
    /// The horizontal advance, in scaled points.
    pub advance: Scaled,
    /// How far a shaper moved the glyph from the pen position, rightwards.
    /// Zero until shaping exists.
    pub x_offset: Scaled,
    /// How far a shaper moved the glyph from the baseline, upwards.
    pub y_offset: Scaled,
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
        /// Shading space (big points) to the page (big points), when the
        /// frame is not a similarity.
        ///
        /// pgf fits a ball to its path with a `concat` that is often not
        /// square -- a wide node stretches the ball sideways -- and the
        /// format then has an ellipse where we would keep one radius.  The
        /// circles above are in *shading* space when this is set, and the
        /// frame is what puts them on the page; SVG says the same thing
        /// with `gradientTransform`.
        affine: Option<Box<[f64; 6]>>,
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
    /// Whether the pattern came from a PDF content stream: its `/BBox`
    /// may exceed the step, so neighbouring cells paint over one another.
    pub pdf_space: bool,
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
    pub shading: Option<Box<Shading>>,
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
        turn: Option<Box<[f64; 6]>>,
        /// How much of the page the fill hides, 1 when opaque.
        opacity: f64,
        /// Where it came from.
        span: SourceSpan,
    },
    /// A bitmap: a `psfile=`/`epsfile=` the engine could read.
    Image {
        /// The image's top-left corner on the page.
        origin: Point,
        /// The top edge, as a vector: the width and the frame's turn.
        u: Point,
        /// The left edge, as a vector.
        v: Point,
        /// The file's own bytes, which the writer hands to the reader.
        data: std::sync::Arc<[u8]>,
        /// What those bytes are, as a media type.
        mime: &'static str,
        /// Whether the writer should interpolate when it scales the bitmap:
        /// a shading's samples are a continuous colour, a `psfile=` is not.
        interpolate: bool,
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
        shading: Option<Box<Shading>>,
        /// A tiling pattern it is filled with instead.
        tiling: Option<Box<Tiling>>,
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
        /// The characters as written, for a shaped run.
        ///
        /// Text mode cannot invert a substitution -- `fi` is one glyph, and no
        /// reverse cmap returns the string the author wrote -- so a shaped run
        /// carries the text itself (docs/12 7.1).
        text: Option<Vec<u32>>,
        /// The transformation the run is drawn under, when a picture has
        /// one: dvips draws text with `moveto` and `show` inside the
        /// current transformation, so a rotated picture rotates its text.
        /// `x` and `y` are in the picture's own space then, not the page's.
        matrix: Option<Box<[f64; 6]>>,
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
            | Op::Image { span, .. }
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

    /// The gradient a path is filled with, if any.
    #[must_use]
    pub fn shading(&self) -> Option<&Shading> {
        match self {
            Op::Path { shading, .. } => shading.as_deref(),
            _ => None,
        }
    }

    /// The tiling pattern a path is filled with, if any.
    #[must_use]
    pub fn tiling(&self) -> Option<&Tiling> {
        match self {
            Op::Path { tiling, .. } => tiling.as_deref(),
            _ => None,
        }
    }

    /// The matrix a turned text run is drawn under, if any.
    #[must_use]
    pub fn text_matrix(&self) -> Option<&[f64; 6]> {
        match self {
            Op::Text { matrix, .. } => matrix.as_deref(),
            _ => None,
        }
    }
}

impl MaskShape {
    /// The gradient this mask shape is filled with, if any.
    #[must_use]
    pub fn shading(&self) -> Option<&Shading> {
        self.shading.as_deref()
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
    /// The prologue joined for the PostScript parser, reused while no new
    /// page hoists a preamble special.
    joined_prologue: String,
    joined_prologue_dirty: bool,
    fonts: Vec<Font>,
    /// How each scene font's codes are read, in the same order as `fonts`.
    code_spaces: Vec<CodeSpace>,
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
    /// Unmatched direction directives met while walking the pages
    /// (e-TeX's `\endL or \endR problem` report).
    direction_problems: prelum_box::direction::LrProblems,
}

impl PartialEq for Scene {
    /// Structural equality over the render-affecting content: the prologue,
    /// font table, code spaces and ops (including page breaks).  Runtime
    /// interpreter state, caches and diagnostic counters are ignored.
    fn eq(&self, other: &Self) -> bool {
        self.prologue == other.prologue
            && self.fonts == other.fonts
            && self.code_spaces == other.code_spaces
            && self.ops == other.ops
    }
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

    /// Where a `psfile=`/`epsfile=` may be looked for.
    pub fn add_input_dir(&mut self, dir: impl Into<std::path::PathBuf>) {
        self.gs.add_input_dir(dir);
    }

    /// Walk a page box onto a sheet of the given paper.
    #[must_use]
    pub fn from_page_on(page: &VList, fonts: &[Font], paper: Paper) -> Scene {
        let mut scene = Scene::default();
        scene.push_page_on(page, fonts, paper);
        scene
    }

    /// Walk a page box whose source fonts carry their code spaces.
    #[must_use]
    pub fn from_page_coded(page: &VList, fonts: &[Font], spaces: &[CodeSpace]) -> Scene {
        let mut scene = Scene::default();
        scene.push_page_inner(page, fonts, spaces, Paper::tight(page));
        scene
    }

    /// Add a PostScript prologue, which the next page runs before it draws.
    ///
    /// This is dvips's `tex.pro` and the rest: the names a `ps:` program
    /// calls are defined there, and without it a program that uses one of
    /// them silently draws nothing.
    pub fn prologue(&mut self, text: &str) {
        self.prologue.push(text.to_string());
        self.joined_prologue_dirty = true;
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
        self.push_page_inner(page, fonts, &[], paper);
    }

    /// The same, with each source font's code space.
    ///
    /// `spaces` is indexed by the font identifier, like `fonts`; a missing
    /// entry reads as a TFM's.
    pub fn push_page_on_coded(
        &mut self,
        page: &VList,
        fonts: &[Font],
        spaces: &[CodeSpace],
        paper: Paper,
    ) {
        self.push_page_inner(page, fonts, spaces, paper);
    }

    /// Walk a shipped horizontal box as a page (`\shipout\hbox{...}`).
    ///
    /// `ship_out` takes either a vbox or an hbox; an hbox page's top edge
    /// sits at the paper's top and its baseline is its height below it.
    pub fn push_hbox_page_on_coded(
        &mut self,
        page: &HList,
        fonts: &[Font],
        spaces: &[CodeSpace],
        paper: Paper,
    ) {
        let dims = page.dims;
        self.push_page_nodes(
            &page.list,
            dims,
            page.setting,
            true,
            fonts,
            spaces,
            paper,
        );
    }

    fn push_page_inner(
        &mut self,
        page: &VList,
        fonts: &[Font],
        spaces: &[CodeSpace],
        paper: Paper,
    ) {
        let dims = page.dims;
        self.push_page_nodes(
            &page.list,
            dims,
            page.setting,
            false,
            fonts,
            spaces,
            paper,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn push_page_nodes(
        &mut self,
        page_list: &[Node],
        dims: Dimensions,
        setting: GlueSetting,
        horizontal_page: bool,
        fonts: &[Font],
        spaces: &[CodeSpace],
        paper: Paper,
    ) {
        // A document says how big its paper is with `\special{papersize=}`,
        // which is what dvips reads too (the `.pro` files write it).  The
        // box knows only `\vsize`.
        let paper = match papersize_list(page_list) {
            Some((width, height)) => Paper {
                width,
                height,
                ..paper
            },
            None => paper,
        };
        // A caller that knows only where the box sits leaves the size zero,
        // and the box says how big the contents are.
        let height = dims.height.saturating_add(dims.depth);
        // dvips treats `\special{!...}` as preamble: it runs before the
        // page's marks wherever it sits.  Running one in place put a driver
        // procedure's `def` after the box that called it -- a fading's
        // `pgfe` at line 16199 against its own `/BP pdfmark` at 67.
        {
            let mut hoisted = Vec::new();
            prologues(page_list, &mut hoisted);
            if !hoisted.is_empty() {
                self.prologue.extend(hoisted);
                self.joined_prologue_dirty = true;
            }
        }
        let paper = Paper {
            width: if paper.width > 0 {
                paper.width
            } else {
                dims.width
            },
            height: if paper.height > 0 {
                paper.height
            } else {
                height
            },
            ..paper
        };
        {
            if self.joined_prologue_dirty {
                self.joined_prologue = self.prologue.join("\n");
                self.joined_prologue_dirty = false;
            }
            let prologue = std::mem::take(&mut self.prologue);
            let joined = std::mem::take(&mut self.joined_prologue);
            let mut gs = std::mem::take(&mut self.gs);
            gs.new_page(micro_gs::Point { x: paper.x, y: paper.y });
            gs.set_paper(paper.width, paper.height);
            let mut pdf_gs = micro_gs::Interpreter::new();
            pdf_gs.new_page(micro_gs::Point { x: 0, y: 0 });
            pdf_gs.set_paper(paper.width, paper.height);
            let height_bp = f64::from(paper.height) / micro_gs::SP_PER_BP;
            let mut no_paths: Vec<micro_gs::Path> = Vec::new();
            pdf_gs.feed(
                &format!("1 0 0 -1 0 {height_bp:.6} pdf_concat"),
                micro_gs::Point { x: 0, y: 0 },
                &mut no_paths,
            );
            let mut walk = Walk {
                scene: self,
                sources: fonts,
                spaces,
                run: None,
                gs,
                masks: 0,
                form_ops: Vec::new(),
                pdf_form: None,
                pdf_forms: Vec::new(),
                pdf_shadings: Vec::new(),
                pdf_streams: Vec::new(),
                pdf_gstates: Vec::new(),
                pdf_patterns: Vec::new(),
                pdf_alpha: 1.0,
                pdf_gs,
                pdf_ctm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                pdf_saved: Vec::new(),
                pdf_origin: (0, paper.height),
                pdf_page_height: paper.height,
                pdf_origin_emitted: (0.0, 0.0),
                pdf_colors: Vec::new(),
                pdf_active: false,
                ship_x: paper.x,
                ship_y: paper.y,
                problems: prelum_box::direction::LrProblems::default(),
            };
            // dvips concatenates the page's `\special{!...}` preamble into
            // one program before the page draws, and the program's
            // `TeXDict begin`/`SDict begin` are only balanced at the *end*
            // of it.  Running the pieces one by one lets each piece's
            // trailing `end`s pull the scaffolding down again, and then the
            // page's own `ps:` specials define `pgf@refx` and friends in a
            // dictionary that is not on the stack when a fading is placed.
            {
                let Walk { gs, scene, masks, form_ops, .. } = &mut walk;
                let page = Point { x: gs.page().x, y: gs.page().y };
                let mut sink = PathSink {
                    ops: &mut scene.ops,
                    masks,
                    form_ops,
                    page,
                };
                gs.prologue(&joined, &mut sink);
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
            if horizontal_page {
                walk.hlist(
                    page_list,
                    dims,
                    paper.x,
                    paper.y.saturating_add(dims.height),
                    setting,
                );
            } else {
                walk.vlist(page_list, dims, paper.x, paper.y, setting);
            }
            walk.flush();
            // The interpreter is the document's, and the prologue is
            // replayed so that a page which hoisted a later driver special
            // sees its definitions.
            let Walk { gs, problems, .. } = walk;
            self.gs = gs;
            self.prologue = prologue;
            self.joined_prologue = joined;
            self.direction_problems.add(problems);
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

    /// Unmatched `\beginL`/`\beginR`/`\endL`/`\endR` counts met in the pages.
    #[must_use]
    pub fn direction_problems(&self) -> prelum_box::direction::LrProblems {
        self.direction_problems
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
        self.add_font_in(font, CodeSpace::Tex)
    }

    /// Enter a font whose codes are read in `space`.
    pub fn add_font_in(&mut self, font: Font, space: CodeSpace) -> FontId {
        let id = FontId(u16::try_from(self.fonts.len()).unwrap_or(u16::MAX));
        self.fonts.push(font);
        self.code_spaces.push(space);
        id
    }

    /// How a font's codes are read.  A font the scene does not know reads as
    /// a TFM's, which is what every `pdftex` document uses.
    #[must_use]
    pub fn code_space(&self, id: FontId) -> CodeSpace {
        self.code_spaces
            .get(id.0 as usize)
            .copied()
            .unwrap_or_default()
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
    text: Option<Vec<u32>>,
    matrix: Option<[f64; 6]>,
    colour: Colour,
    opacity: f64,
}

/// The walk: the scene being built, the source font table, and the run.
/// The paper a page box declares, from `\special{papersize=<w>pt,<h>pt}`.
fn papersize_list(page: &[Node]) -> Option<(Scaled, Scaled)> {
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
    for node in page {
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

impl PathSink<'_> {
    fn record_mask(&mut self, paths: &[micro_gs::Path], matrix: [f64; 6]) -> Option<u64> {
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

    fn record_path(&mut self, path: &micro_gs::Path) {
        // A fade covers the shape it fades: pgf builds the mask's matrix from
        // that shape's box, and the driver's mask is the 100x100 box around
        // it.  The engine records the box where the fading was *defined* and
        // the ramp where the page anchors it, so a box that was laid out one
        // box away leaves the mask's alpha off the fill altogether
        // (`tikz-transparency/019` and `020`).  When the mask's box lies
        // entirely off the paint it was set for, it is moved onto it; a mask
        // that overlaps its paint at all is left where the fade put it.
        if let Some(id) = path.mask {
            let painted = path_bounds(
                &Point {
                    x: path.start.x,
                    y: path.start.y,
                },
                &path.segments.iter().map(segment).collect::<Vec<_>>(),
            );
            for op in self.ops.iter_mut().rev() {
                let Op::Mask { id: masked, shapes, matrix, .. } = op else {
                    continue;
                };
                if *masked != id || shapes.is_empty() {
                    continue;
                }
                let box_ = mask_bounds(shapes, *matrix);
                let apart = painted.2 < box_.0
                    || painted.0 > box_.2
                    || painted.3 < box_.1
                    || painted.1 > box_.3;
                if apart {
                    matrix[4] += f64::from(middle(painted.0, painted.2) - middle(box_.0, box_.2))
                        / micro_gs::SP_PER_BP;
                    matrix[5] += f64::from(middle(painted.1, painted.3) - middle(box_.1, box_.3))
                        / micro_gs::SP_PER_BP;
                }
                break;
            }
        }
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
            shading: path.shading.as_ref().map(shading_of).map(Box::new),
            tiling: path.tiling.as_ref().map(tiling_of).map(Box::new),
            blend: path.blend.clone(),
            mask: path.mask,

            opacity: path.opacity,
            span: SourceSpan::SYNTHETIC,
        });
    }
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
        self.record_mask(&paths, matrix)
    }

    fn mask_ref(&mut self, paths: &[micro_gs::Path], matrix: [f64; 6]) -> Option<u64> {
        self.record_mask(paths, matrix)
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

    fn image(&mut self, image: micro_gs::Image) {
        self.ops.push(Op::Image {
            origin: Point {
                x: image.origin.x,
                y: image.origin.y,
            },
            u: Point {
                x: image.u.x,
                y: image.u.y,
            },
            v: Point {
                x: image.v.x,
                y: image.v.y,
            },
            data: image.data,
            mime: image.mime,
            interpolate: image.interpolate,
            span: SourceSpan::SYNTHETIC,
        });
    }

    fn path(&mut self, path: micro_gs::Path) {
        self.record_path(&path);
    }

    fn path_ref(&mut self, path: &micro_gs::Path) {
        self.record_path(path);
    }
}

/// PDF's operator names, which are PostScript's with the vowels taken out.
///
/// `pdf:code` carries a fragment of a PDF content stream.  The path and
/// colour operators are the PostScript ones -- `m` is `moveto`, `S` is
/// `stroke`, `RG` is `setrgbcolor` -- so a fragment becomes a program by
/// renaming each operator.  The few PDF operators with no counterpart
/// (`re`, `f*`, the shading and text operators) are left as they are; the
/// interpreter reports an unknown name the way it reports any other.
fn pdf_operators(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    for word in text.split_whitespace() {
        let ps = match word {
            "q" => "gsave",
            "Q" => "grestore",
            "w" => "setlinewidth",
            "m" => "moveto",
            "l" => "lineto",
            "c" => "curveto",
            // `v` and `y` are cubics with one shared end or control point,
            // so they carry four operands, not six; `curveto` would read the
            // stack wrong.  micro-gs has the two shapes as their own names.
            "v" => "pdfvcurveto",
            "y" => "pdfycurveto",
            "h" => "closepath",
            "S" => "stroke",
            "s" => "closepath stroke",
            "f" | "F" => "fill",
            "f*" => "eofill",
            // PDF paints a path with these two operators when it fills and
            // strokes at once.  pgf's dvipdfmx driver writes `B` for every
            // `\pgfusepath{fill,stroke}`; unmapped, micro-gs saw an unknown
            // name and dropped the path, which is why a plain pgfpicture
            // under `xetex` drew nothing.
            "B" => "pdf_fillstroke",
            "B*" => "pdf_eofillstroke",
            "b" => "closepath pdf_fillstroke",
            "b*" => "closepath pdf_eofillstroke",
            "n" => "newpath",
            "W" => "clip",
            "W*" => "eoclip",
            // Line cap, join and dash: `1 J 1 j` is what pgf sets before an
            // arrow tip, and a mitred butt-capped tip is half a point
            // shorter than the reference's round one.
            "cm" => "pdf_concat",
            "J" => "setlinecap",
            "j" => "setlinejoin",
            "d" => "setdash",
            // PDF keeps fill and stroke colours apart; `rg` recolours the
            // fill, `RG` the stroke (the ball in base-animations/001 is a
            // light fill inside a darker outline).
            "g" => "pdf_fillgray",
            "G" => "pdf_strokegray",
            "rg" => "pdf_fillrgb",
            "RG" => "pdf_strokrgb",
            "k" => "pdf_fillcmyk",
            "K" => "pdf_strokecmyk",
            other => other,
        };
        out.push_str(ps);
        out.push(' ');
    }
    out
}

/// A value a `pdf:` special writes in its own PDF syntax.
///
/// dvipdfmx's resource commands carry whole dictionaries -- `pdf:put
/// @resources << /Shading << /Sh << /ShadingType 2 ... >> >> >>` -- so the
/// argument is read as PDF objects rather than as whitespace-separated
/// words.  Only what the driver writes is modelled: numbers, names, arrays,
/// dictionaries, booleans, strings and `@name` references.
#[derive(Clone, PartialEq, Debug)]
enum PdfValue {
    /// A number.
    Num(f64),
    /// A `/name`.
    Name(String),
    /// A `(string)`.
    Text(String),
    /// `true` or `false`.
    Bool(bool),
    /// An `[array]`.
    Array(Vec<PdfValue>),
    /// A `<< /key value >>` dictionary, in the order written.
    Dict(Vec<(String, PdfValue)>),
    /// An `@name` reference to another object.
    Ref(String),
}

impl PdfValue {
    /// The entry a dictionary holds under `key`.
    fn get(&self, key: &str) -> Option<&PdfValue> {
        let PdfValue::Dict(entries) = self else {
            return None;
        };
        entries
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    /// The number a value is, if it is one.
    fn num(&self) -> Option<f64> {
        match self {
            PdfValue::Num(n) => Some(*n),
            _ => None,
        }
    }

    /// The numbers an array holds.
    fn numbers(&self) -> Option<Vec<f64>> {
        let PdfValue::Array(values) = self else {
            return None;
        };
        values.iter().map(PdfValue::num).collect()
    }
}

/// A reader for the PDF syntax a `pdf:` special's argument is written in.
struct PdfSyntax<'a> {
    text: &'a [u8],
    at: usize,
}

impl<'a> PdfSyntax<'a> {
    /// A reader over `text`.
    fn new(text: &'a str) -> PdfSyntax<'a> {
        PdfSyntax {
            text: text.as_bytes(),
            at: 0,
        }
    }

    /// The next value, or `None` when the text runs out or is malformed.
    fn value(&mut self) -> Option<PdfValue> {
        self.skip();
        let next = *self.text.get(self.at)?;
        match next {
            b'<' if self.text.get(self.at + 1) == Some(&b'<') => self.dictionary(),
            b'[' => self.array(),
            b'/' => self.name().map(PdfValue::Name),
            b'(' => self.string().map(PdfValue::Text),
            b'@' => self.name().map(PdfValue::Ref),
            b'-' | b'+' | b'.' | b'0'..=b'9' => self.number().map(PdfValue::Num),
            _ => {
                let word = self.word()?;
                match word {
                    "true" => Some(PdfValue::Bool(true)),
                    "false" => Some(PdfValue::Bool(false)),
                    _ => None,
                }
            }
        }
    }

    /// Skip whitespace and `%` comments.
    fn skip(&mut self) {
        while let Some(&byte) = self.text.get(self.at) {
            match byte {
                b' ' | b'\t' | b'\r' | b'\n' | b'\x0c' | b'\0' => self.at += 1,
                b'%' => {
                    while let Some(&byte) = self.text.get(self.at) {
                        self.at += 1;
                        if byte == b'\n' {
                            break;
                        }
                    }
                }
                _ => break,
            }
        }
    }

    /// A `<< /key value ... >>` dictionary.
    fn dictionary(&mut self) -> Option<PdfValue> {
        self.at += 2;
        let mut entries = Vec::new();
        loop {
            self.skip();
            match *self.text.get(self.at)? {
                b'>' => {
                    if self.text.get(self.at + 1) != Some(&b'>') {
                        return None;
                    }
                    self.at += 2;
                    return Some(PdfValue::Dict(entries));
                }
                b'/' => {
                    let key = self.name()?;
                    let value = self.value()?;
                    entries.push((key, value));
                }
                _ => return None,
            }
        }
    }

    /// An `[value ...]` array.
    fn array(&mut self) -> Option<PdfValue> {
        self.at += 1;
        let mut values = Vec::new();
        loop {
            self.skip();
            if *self.text.get(self.at)? == b']' {
                self.at += 1;
                return Some(PdfValue::Array(values));
            }
            values.push(self.value()?);
        }
    }

    /// A `/name` or `@name`, without its sigil.
    fn name(&mut self) -> Option<String> {
        self.at += 1;
        let start = self.at;
        while let Some(&byte) = self.text.get(self.at) {
            if is_delimiter(byte) {
                break;
            }
            self.at += 1;
        }
        if self.at == start {
            return None;
        }
        Some(String::from_utf8_lossy(&self.text[start..self.at]).into_owned())
    }

    /// A `(string)`, with nested parentheses.
    fn string(&mut self) -> Option<String> {
        self.at += 1;
        let start = self.at;
        let mut depth = 1usize;
        while let Some(&byte) = self.text.get(self.at) {
            self.at += 1;
            match byte {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        let end = self.at - 1;
                        return Some(String::from_utf8_lossy(&self.text[start..end]).into_owned());
                    }
                }
                b'\\' => self.at += 1,
                _ => {}
            }
        }
        None
    }

    /// A number, with an optional sign and fraction.
    fn number(&mut self) -> Option<f64> {
        let start = self.at;
        if matches!(self.text.get(self.at), Some(b'-' | b'+')) {
            self.at += 1;
        }
        while let Some(&byte) = self.text.get(self.at) {
            if byte.is_ascii_digit() || byte == b'.' {
                self.at += 1;
            } else {
                break;
            }
        }
        std::str::from_utf8(&self.text[start..self.at])
            .ok()?
            .parse()
            .ok()
    }

    /// A bare word.
    fn word(&mut self) -> Option<&'a str> {
        let start = self.at;
        while let Some(&byte) = self.text.get(self.at) {
            if is_delimiter(byte) {
                break;
            }
            self.at += 1;
        }
        if self.at == start {
            return None;
        }
        std::str::from_utf8(&self.text[start..self.at]).ok()
    }
}

/// The first PDF value in `text`, if it starts with one.
fn pdf_value(text: &str) -> Option<PdfValue> {
    PdfSyntax::new(text).value()
}

/// Whether a byte ends a PDF name or number.
fn is_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b' ' | b'\t' | b'\r' | b'\n' | b'\x0c' | b'\0' | b'/' | b'[' | b']' | b'<' | b'>'
            | b'(' | b')' | b'%' | b'{' | b'}'
    )
}

/// One length of big points, in scaled points.
fn sp_of(bp: f64) -> Scaled {
    (bp * micro_gs::SP_PER_BP).round() as Scaled
}

/// The shading a `/ShadingType 2` or `/ShadingType 3` dictionary describes.
///
/// The coordinates are in the form's own space, y up from the box's lower
/// left corner, and the scene draws y down from the box's upper left, so
/// `height` is what turns one into the other.  A `/ShadingType 1` (a
/// function of two variables, with a `/Matrix` and a type 4 function) is a
/// sampling no gradient can express and is left alone.
fn pdf_shading(dict: &PdfValue, height: Scaled) -> Option<Shading> {
    let kind = dict.get("ShadingType")?.num()? as i32;
    let coords = dict.get("Coords")?.numbers()?;
    let stops = pdf_stops(dict.get("Function")?)?;
    let point = |x: f64, y: f64| Point {
        x: sp_of(x),
        y: height.saturating_sub(sp_of(y)),
    };
    match kind {
        2 if coords.len() == 4 => Some(Shading::Linear {
            from: point(coords[0], coords[1]),
            to: point(coords[2], coords[3]),
            stops,
        }),
        3 if coords.len() == 6 => Some(Shading::Radial {
            from: point(coords[0], coords[1]),
            from_radius: sp_of(coords[2]),
            to: point(coords[3], coords[4]),
            to_radius: sp_of(coords[5]),
            affine: None,
            stops,
        }),
        _ => None,
    }
}

/// The pattern a PDF `scn` selects: `cs <tint> /P scn`.  The tint is the
/// numbers before the name; the name is the last `/`-token.
fn pattern_selection(argument: &str) -> Option<(String, Option<micro_gs::Colour>)> {
    let words: Vec<&str> = argument.split_whitespace().collect();
    if words.last().copied() != Some("scn") {
        return None;
    }
    let at = words.iter().rposition(|word| word.starts_with('/'))?;
    let name = words[at].strip_prefix('/')?.to_string();
    let numbers: Vec<f64> = words[..at]
        .iter()
        .filter_map(|word| word.parse().ok())
        .collect();
    let channel = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let tint = match numbers.as_slice() {
        [r, g, b] => Some(micro_gs::Colour::Rgb(
            channel(*r),
            channel(*g),
            channel(*b),
        )),
        [g] => Some(micro_gs::Colour::Gray(channel(*g))),
        _ => None,
    };
    Some((name, tint))
}

/// The fill and stroke colour a `pdf:bcolor` names.
///
/// dvipdfmx takes the colour as an array -- one number is gray, three are
/// RGB, four are CMYK -- and a `fill` or `stroke` word may name one of the
/// pair alone.  Without a word, one array sets both and two set the fill
/// and then the stroke.
fn pdf_colour_pair(text: &str) -> Option<(Option<micro_gs::Colour>, Option<micro_gs::Colour>)> {
    let channel = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let colour = |values: &[f64]| -> Option<micro_gs::Colour> {
        match values {
            [g] => Some(micro_gs::Colour::Gray(channel(*g))),
            [r, g, b] => Some(micro_gs::Colour::Rgb(
                channel(*r),
                channel(*g),
                channel(*b),
            )),
            [c, m, y, k] => Some(micro_gs::Colour::Rgb(
                (255.0 * (1.0 - c) * (1.0 - k)).round() as u8,
                (255.0 * (1.0 - m) * (1.0 - k)).round() as u8,
                (255.0 * (1.0 - y) * (1.0 - k)).round() as u8,
            )),
            _ => None,
        }
    };
    let mut groups: Vec<(Option<bool>, micro_gs::Colour)> = Vec::new();
    let mut target: Option<bool> = None;
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        let c = rest.chars().next()?;
        if c.is_whitespace() {
            at += c.len_utf8();
        } else if c == '[' {
            let end = rest.find(']')?;
            let values: Vec<f64> = rest[1..end]
                .split_whitespace()
                .filter_map(|word| word.parse().ok())
                .collect();
            groups.push((target.take(), colour(&values)?));
            at += end + 1;
        } else {
            let end = rest
                .find(char::is_whitespace)
                .unwrap_or(rest.len());
            match &rest[..end] {
                "fill" => target = Some(true),
                "stroke" => target = Some(false),
                // A colour-space name (`/DeviceRGB`), which the numbers
                // that follow already speak for.
                _ => {}
            }
            at += end;
        }
    }
    match groups.as_slice() {
        [] => None,
        [(None, colour)] => Some((Some(*colour), Some(*colour))),
        [(Some(true), colour)] => Some((Some(*colour), None)),
        [(Some(false), colour)] => Some((None, Some(*colour))),
        [(None, fill), (None, stroke)] => Some((Some(*fill), Some(*stroke))),
        [(Some(true), fill), (Some(false), stroke)] => Some((Some(*fill), Some(*stroke))),
        [(Some(false), stroke), (Some(true), fill)] => Some((Some(*fill), Some(*stroke))),
        _ => None,
    }
}

/// The paint a `pdf:put` names: a gradient the SVG writer can say, or a
/// functional shading sampled into a bitmap.
fn pdf_paint(dict: &PdfValue, height: Scaled, streams: &[(String, PdfStream)]) -> Option<PdfPaint> {
    if let Some(shading) = pdf_shading(dict, height) {
        return Some(PdfPaint::Shading(shading));
    }
    pdf_function_image(dict, height, streams)
}

/// A `/ShadingType 1` shading: a PostScript calculator function
/// (`/FunctionType 4`) over a box.  dvipdfmx writes a functional shading
/// this way, with the program in a `pdf:stream` the dictionary names, so the
/// samples are computed here and painted as a bitmap.
fn pdf_function_image(
    dict: &PdfValue,
    height: Scaled,
    streams: &[(String, PdfStream)],
) -> Option<PdfPaint> {
    if dict.get("ShadingType")?.num()? as i32 != 1 {
        return None;
    }
    let domain = dict.get("Domain")?.numbers()?;
    if domain.len() != 4 {
        return None;
    }
    let (x0, x1, y0, y1) = (domain[0], domain[1], domain[2], domain[3]);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let matrix = match dict.get("Matrix").and_then(PdfValue::numbers) {
        Some(m) if m.len() == 6 => [m[0], m[1], m[2], m[3], m[4], m[5]],
        _ => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
    };
    let PdfValue::Ref(name) = dict.get("Function")? else {
        return None;
    };
    let (_, stream) = streams.iter().find(|(named, _)| named == name)?;
    if stream.dict.as_ref()?.get("FunctionType")?.num()? as i32 != 4 {
        return None;
    }
    let program = stream.data.as_str();
    // pgf samples a functional shading once per big point, which is what a
    // printed page shows; the cap keeps a runaway box from taking the page
    // down with it.
    let nx = (f64::ceil(x1 - x0) as usize).clamp(1, 256);
    let ny = (f64::ceil(y1 - y0) as usize).clamp(1, 256);
    let mut gs = micro_gs::Interpreter::new();
    let mut pixels = Vec::with_capacity(nx * ny * 3);
    for row in 0..ny {
        let y = y1 - (row as f64 + 0.5) * (y1 - y0) / ny as f64;
        for col in 0..nx {
            let x = x0 + (col as f64 + 0.5) * (x1 - x0) / nx as f64;
            let out = gs.call_function(program, &[x, y])?;
            let rgb = match out.as_slice() {
                [r, g, b] => [channel(*r), channel(*g), channel(*b)],
                [g] => [channel(*g); 3],
                _ => return None,
            };
            pixels.extend_from_slice(&rgb);
        }
    }
    let data = micro_gs::png::rgb(nx as u32, ny as u32, &pixels);
    // The domain's corners in the form's own space: x to the right, y down
    // from the box's top, the same flip `pdf_shading` makes.
    let place = |x: f64, y: f64| {
        let px = matrix[0] * x + matrix[2] * y + matrix[4];
        let py = matrix[1] * x + matrix[3] * y + matrix[5];
        Point {
            x: sp_of(px),
            y: height.saturating_sub(sp_of(py)),
        }
    };
    let origin = place(x0, y1);
    let right = place(x1, y1);
    let down = place(x0, y0);
    Some(PdfPaint::Image {
        origin,
        u: Point {
            x: right.x - origin.x,
            y: right.y - origin.y,
        },
        v: Point {
            x: down.x - origin.x,
            y: down.y - origin.y,
        },
        data: data.into(),
        mime: "image/png",
    })
}

/// The colour stops a PDF function describes, as fractions of the way along.
///
/// pgf uses two of them: a `/FunctionType 2` exponential, which is one run
/// from `/C0` to `/C1`, and a `/FunctionType 3` stitching of several of
/// them, which is how a shading with more than two stops is written.  The
/// `/Encode` array only re-parameterises the parts and every one pgf writes
/// is `[0 1]`, so a part runs over its whole slice of the domain.
fn pdf_stops(function: &PdfValue) -> Option<Vec<(f64, Colour)>> {
    match function.get("FunctionType")?.num()? as i32 {
        2 => Some(vec![
            (0.0, pdf_colour(function, "C0")?),
            (1.0, pdf_colour(function, "C1")?),
        ]),
        3 => {
            let PdfValue::Array(parts) = function.get("Functions")? else {
                return None;
            };
            let bounds = function
                .get("Bounds")
                .and_then(PdfValue::numbers)
                .unwrap_or_default();
            let domain = function
                .get("Domain")
                .and_then(PdfValue::numbers)
                .unwrap_or_else(|| vec![0.0, 1.0]);
            let (low, high) = (*domain.first()?, *domain.get(1)?);
            let span = if high > low { high - low } else { 1.0 };
            let mut stops = Vec::new();
            let mut at = low;
            for (index, part) in parts.iter().enumerate() {
                let end = bounds.get(index).copied().unwrap_or(high);
                let pair = pdf_stops(part)?;
                stops.push(((at - low) / span, pair.first()?.1));
                stops.push(((end - low) / span, pair.last()?.1));
                at = end;
            }
            Some(stops)
        }
        _ => None,
    }
}

/// A colour a function's `/C0` or `/C1` names.
fn pdf_colour(function: &PdfValue, key: &str) -> Option<Colour> {
    match function.get(key)?.numbers()?.as_slice() {
        [r, g, b] => Some(Colour::Rgb(channel(*r), channel(*g), channel(*b))),
        [g] => Some(Colour::Gray(channel(*g))),
        _ => None,
    }
}

/// A colour component, 0 to 1, as a byte.
fn channel(v: f64) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// A form a `pdf:` driver defines: a box, the resources that name its
/// paint, and the content that fills it.
///
/// dvipdfmx defines every shading, transparency group and soft mask this
/// way: `pdf:bxobj @name width <w> height <h>`, the content, and
/// `pdf:exobj`.  The form is placed later, and only when a `pdf:uxobj`
/// names it -- an object that only a resource dictionary refers to (a
/// soft mask's `/SMask`, say) is never drawn on the page.
/// A stream a `pdf:stream` special defined: a function program and its
/// dictionary.  dvipdfmx writes a functional shading's calculator function
/// this way and the shading dictionary names it with `@name`.
#[derive(Clone, Debug)]
struct PdfStream {
    data: String,
    dict: Option<PdfValue>,
}

/// What a `pdf:put` named for `sh`: a gradient the scene can write, or a
/// bitmap a functional shading was sampled into.
#[derive(Clone, Debug)]
enum PdfPaint {
    Shading(Shading),
    Image {
        origin: Point,
        u: Point,
        v: Point,
        data: std::sync::Arc<[u8]>,
        mime: &'static str,
    },
}

struct PdfForm {
    /// The object name, without the `@` the driver writes it with.
    name: Vec<u8>,
    /// The box's width.
    width: Scaled,
    /// The box's height.
    height: Scaled,
    /// What the form paints, in its own space: the origin at the box's
    /// upper left corner, x to the right and y down, which is the scene's
    /// own convention and so needs no flip in the writer.
    ops: Vec<Op>,
    /// The paints `pdf:put @resources` named, in the same space.
    shadings: Vec<(String, PdfPaint)>,
    /// The graphics states `pdf:put @resources` named: their alpha.
    gstates: Vec<(String, f64)>,
    /// The alpha a `/GSn gs` selected while the form was defined, if any;
    /// the form is composited at it when it is placed.
    alpha: Option<f64>,
    /// Whether the content is written in the box's space.
    ///
    /// A shading is a paint of the box and is recorded that way.  The
    /// content of a transparency group is page content the interpreter
    /// drew -- glyphs, rules, paths -- and it is already in page
    /// coordinates, so placing it must not move it again.
    boxed: bool,
}

impl PdfForm {
    /// A form just opened, with an empty box.
    fn new(name: &str) -> PdfForm {
        PdfForm {
            name: name.as_bytes().to_vec(),
            width: 0,
            height: 0,
            ops: Vec::new(),
            shadings: Vec::new(),
            gstates: Vec::new(),
            alpha: None,
            boxed: false,
        }
    }
}

/// Whether a special is dvips's own `PSfile=`/`EPSfile=` inclusion.
///
/// dvips spells it with a capital P or E at the start of the special, and the
/// value follows as `PSfile="name.eps"` (or `epsfile=...`) with the box and
/// size beside it.  Both spellings are recognized case-insensitively.
fn file_special(text: &[u8]) -> bool {
    text.get(..7)
        .is_some_and(|head| head.eq_ignore_ascii_case(b"psfile="))
        || text
            .get(..8)
            .is_some_and(|head| head.eq_ignore_ascii_case(b"epsfile="))
}
/// Split dvips's `llx=72` parameters off a `ps:` special's program.
///
/// dvips reads the key/value pairs out of the special's text and hands the
/// numbers to the prologue; what is left is the program.  Only plain numbers
/// are taken (`hsize=10cm` is dvips's unit syntax and is left alone), and a
/// `psfile=` the engine cannot read stays in the program, where it is
/// recorded as a name nothing answered.
type SpecialParameter<'a> = (&'a str, f64);
type SpecialFile<'a> = (&'a str, &'a str);

fn special_parameters(
    text: &str,
) -> (Vec<SpecialParameter<'_>>, Vec<SpecialFile<'_>>, String) {
    const NAMES: [&str; 14] = [
        "llx", "lly", "urx", "ury", "hsize", "vsize", "hoffset", "voffset", "hscale", "vscale",
        "angle", "clip", "rwi", "rhi",
    ];
    let mut params = Vec::new();
    let mut files = Vec::new();
    let mut program = String::new();
    for token in text.split_whitespace() {
        let mut taken = false;
        if let Some((name, value)) = token.split_once('=') {
            let key = name.to_ascii_lowercase();
            if key == "psfile" || key == "epsfile" {
                // The name dvips passes to the prologue, quotes and all; the
                // engine reads the pixels out of it when it can.
                files.push((name, value.trim_matches('"')));
                taken = true;
            } else if NAMES.contains(&key.as_str()) {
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
    (params, files, program)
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
            text,
            matrix,
            colour,
            opacity,
            span,
        } => {
            let (x, y) = match matrix {
                Some(_) => (x, y),
                None => (x.saturating_sub(dx), y.saturating_sub(dy)),
            };
            Op::Text {
                x,
                y,
                font,
                width,
                glyphs,
                text,
                matrix: matrix.map(|m| Box::new(moved(*m))),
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
                turn: turn.map(|m| Box::new(moved(*m))),
                opacity,
                span,
            }
        }
        other => other,
    }
}

/// The box a path covers: left, top, right, bottom.
fn path_bounds(start: &Point, segments: &[Segment]) -> (Scaled, Scaled, Scaled, Scaled) {
    let (mut left, mut top, mut right, mut bottom) = (start.x, start.y, start.x, start.y);
    let mut bump = |p: Point| {
        left = left.min(p.x);
        top = top.min(p.y);
        right = right.max(p.x);
        bottom = bottom.max(p.y);
    };
    for segment in segments {
        match segment {
            Segment::Move(p) | Segment::Line(p) => bump(*p),
            Segment::Cubic { control1, control2, to } => {
                bump(*control1);
                bump(*control2);
                bump(*to);
            }
            Segment::Close => {}
        }
    }
    (left, top, right, bottom)
}

/// The box a mask's shapes cover once its matrix places them, in page scaled
/// points.  A shape's curves are bounded by their control points, which is
/// what a fade's ramp needs: the ramp is a line or a circle, not a curve.
fn mask_bounds(shapes: &[MaskShape], matrix: [f64; 6]) -> (Scaled, Scaled, Scaled, Scaled) {
    let [a, b, c, d, e, f] = matrix;
    let at = |p: Point| Point {
        x: ((a * f64::from(p.x) / micro_gs::SP_PER_BP
            + c * f64::from(p.y) / micro_gs::SP_PER_BP
            + e)
            * micro_gs::SP_PER_BP)
            .round() as Scaled,
        y: ((b * f64::from(p.x) / micro_gs::SP_PER_BP
            + d * f64::from(p.y) / micro_gs::SP_PER_BP
            + f)
            * micro_gs::SP_PER_BP)
            .round() as Scaled,
    };
    let (mut left, mut top, mut right, mut bottom) = (Scaled::MAX, Scaled::MAX, Scaled::MIN, Scaled::MIN);
    let mut bump = |p: Point| {
        let p = at(p);
        left = left.min(p.x);
        top = top.min(p.y);
        right = right.max(p.x);
        bottom = bottom.max(p.y);
    };
    for shape in shapes {
        bump(shape.start);
        for segment in &shape.segments {
            match segment {
                Segment::Move(p) | Segment::Line(p) => bump(*p),
                Segment::Cubic { control1, control2, to } => {
                    bump(*control1);
                    bump(*control2);
                    bump(*to);
                }
                Segment::Close => {}
            }
        }
    }
    (left, top, right, bottom)
}

/// The middle of a span.
fn middle(near: Scaled, far: Scaled) -> Scaled {
    near / 2 + far / 2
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
        shading: path.shading.as_ref().map(shading_of).map(Box::new),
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
        pdf_space: tiling.pdf_space,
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
            affine,
            stops: at,
        } => Shading::Radial {
            from: Point { x: from.x, y: from.y },
            from_radius: *from_radius as Scaled,
            to: Point { x: to.x, y: to.y },
            to_radius: *to_radius as Scaled,
            affine: affine.as_ref().map(|m| Box::new(*m)),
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

fn affine_is_identity(m: &[f64; 6]) -> bool {
    (m[0] - 1.0).abs() < 1e-9
        && m[1].abs() < 1e-9
        && m[2].abs() < 1e-9
        && (m[3] - 1.0).abs() < 1e-9
        && m[4].abs() < 1e-9
        && m[5].abs() < 1e-9
}

/// Round a big-point coordinate the way pdfTeX prints it to
/// `\pdfdecimaldigits` (three) decimal places.
fn pdf_decimal(value: f64) -> f64 {
    let rounded = (value * 1000.0).round() / 1000.0;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

fn affine_compose(inner: [f64; 6], outer: [f64; 6]) -> [f64; 6] {
    let [a, b, c, d, e, f] = inner;
    let [oa, ob, oc, od, oe, of] = outer;
    [
        a * oa + b * oc,
        a * ob + b * od,
        c * oa + d * oc,
        c * ob + d * od,
        e * oa + f * oc + oe,
        e * ob + f * od + of,
    ]
}

fn parse_pdf_matrix(data: &[u8]) -> Option<[f64; 4]> {
    let text = std::str::from_utf8(data).ok()?;
    let values: Vec<f64> = text
        .split_whitespace()
        .filter_map(|word| word.parse().ok())
        .collect();
    match values.as_slice() {
        [a, b, c, d, ..] => Some([*a, *b, *c, *d]),
        _ => None,
    }
}

struct Walk<'a> {
    scene: &'a mut Scene,
    sources: &'a [Font],
    /// The code space of each source font, by the same index as `sources`.
    spaces: &'a [CodeSpace],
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
    /// The `pdf:` form being defined, if one is open.
    pdf_form: Option<PdfForm>,
    /// The `pdf:` forms the page has defined, by object name.
    pdf_forms: Vec<PdfForm>,
    /// The paints a `pdf:put @resources` named outside a form.
    pdf_shadings: Vec<(String, PdfPaint)>,
    /// The function streams the page has defined, by object name.
    pdf_streams: Vec<(String, PdfStream)>,
    /// The graphics states a page-level `pdf:put` named: their alpha.
    pdf_gstates: Vec<(String, f64)>,
    /// The tiling patterns `pdf:put @pgfpatterns` named, and the object
    /// that holds each.
    pdf_patterns: Vec<(String, String)>,
    /// The alpha a page-level `/GSn gs` selected.
    pdf_alpha: f64,
    /// The pdfTeX PDF backend's independent interpreter: raw PDF content
    /// emitted by `\pdfliteral` and colour stacks maps PDF page coordinates to
    /// the scene.
    pdf_gs: micro_gs::Interpreter,
    /// The PDF graphics transformation on absolute DVI page coordinates,
    /// top-down big points to scene top-down big points.
    pdf_ctm: [f64; 6],
    /// The PDF graphics state stack (`q`/`Q`, `\pdfsave`/`\pdfrestore`).
    pdf_saved: Vec<[f64; 6]>,
    /// pdfTeX's current PDF origin in absolute DVI scaled points.
    pdf_origin: (Scaled, Scaled),
    /// The page height, which turns the top-down DVI origin into PDF's
    /// bottom-up coordinate.
    pdf_page_height: Scaled,
    /// The absolute PDF origin last handed to the interpreter, in big points
    /// rounded to pdfTeX's `\pdfdecimaldigits` (3).
    pdf_origin_emitted: (f64, f64),
    /// Colour stack state: current colour and saved colours per stack.
    pdf_colors: Vec<(Vec<u8>, Vec<Vec<u8>>)>,
    /// Whether a PDF backend operation has set the drawing state.
    pdf_active: bool,
    /// The origin of the top-level box being shipped out, for `\gleaders`.
    ship_x: Scaled,
    ship_y: Scaled,
    /// Unmatched direction directives met on the page.
    problems: prelum_box::direction::LrProblems,
}

impl Walk<'_> {
    fn current_paint(&self) -> (micro_gs::Colour, f64) {
        if self.pdf_active {
            self.pdf_gs.current_paint()
        } else {
            self.gs.current_paint()
        }
    }

    fn pdf_matrix(&self) -> Option<[f64; 6]> {
        (!affine_is_identity(&self.pdf_ctm)).then_some(self.pdf_ctm)
    }

    fn pdf_gs_feed(&mut self, program: &str, x: Scaled, y: Scaled) {
        let Walk {
            pdf_gs,
            scene,
            masks,
            form_ops,
            ..
        } = self;
        let mut sink = PathSink {
            ops: &mut scene.ops,
            masks,
            form_ops,
            page: Point { x: 0, y: 0 },
        };
        pdf_gs.feed(program, micro_gs::Point { x, y }, &mut sink);
    }

    fn pdf_set_origin(&mut self, x: Scaled, y: Scaled) {
        self.pdf_origin = (x, y);
        // pdfTeX prints every origin as a decimal with `\pdfdecimaldigits`
        // (three by default) and emits the shift from the previously printed
        // one, so the rounded absolute positions are what the page's content
        // sees -- not a rounding of each difference.
        let origin_x = pdf_decimal(f64::from(x) / micro_gs::SP_PER_BP);
        let origin_y = pdf_decimal(f64::from(self.pdf_page_height - y) / micro_gs::SP_PER_BP);
        let (old_x, old_y) = self.pdf_origin_emitted;
        self.pdf_origin_emitted = (origin_x, origin_y);
        let dx = origin_x - old_x;
        let dy = origin_y - old_y;
        if dx.abs() >= 1e-9 || dy.abs() >= 1e-9 {
            self.pdf_gs_feed(
                &format!("1 0 0 1 {dx:.3} {dy:.3} pdf_concat"),
                x,
                y,
            );
        }
    }

    fn pdf_cm(&mut self, m: [f64; 6]) {
        let ox = f64::from(self.pdf_origin.0) / micro_gs::SP_PER_BP;
        let oy = f64::from(self.pdf_origin.1) / micro_gs::SP_PER_BP;
        let to_user = [1.0, 0.0, 0.0, -1.0, -ox, oy];
        let from_user = [1.0, 0.0, 0.0, -1.0, ox, oy];
        let mapped = affine_compose(affine_compose(affine_compose(to_user, m), from_user), self.pdf_ctm);
        self.pdf_ctm = mapped;
    }

    fn pdf_apply_ops(&mut self, text: &str) {
        let mut history: Vec<&str> = Vec::with_capacity(6);
        for word in text.split_whitespace() {
            match word {
                "q" => self.pdf_saved.push(self.pdf_ctm),
                "Q" => {
                    if let Some(saved) = self.pdf_saved.pop() {
                        self.pdf_ctm = saved;
                    }
                }
                "cm" if history.len() >= 6 => {
                    let numbers: Option<Vec<f64>> = history[history.len() - 6..]
                        .iter()
                        .map(|part| part.parse().ok())
                        .collect();
                    if let Some(numbers) = numbers {
                        if let [a, b, c, d, e, f] = numbers[..] {
                            self.pdf_cm([a, b, c, d, e, f]);
                        }
                    }
                }
                _ => {}
            }
            if history.len() == 6 {
                history.remove(0);
            }
            history.push(word);
        }
    }

    fn pdf_feed_text(&mut self, text: &str, x: Scaled, y: Scaled) {
        self.pdf_apply_ops(text);
        let program = pdf_operators(text);
        self.pdf_gs_feed(&program, x, y);
    }

    fn pdf_whatsit(&mut self, what: PdfWhat<'_>, x: Scaled, y: Scaled) {
        if matches!(
            what,
            PdfWhat::Dest(_)
                | PdfWhat::Extension(_)
                | PdfWhat::RefObj(_)
                | PdfWhat::Thread { .. }
        ) {
            return;
        }
        self.pdf_active = true;
        match what {
            PdfWhat::Dest(_)
            | PdfWhat::Extension(_)
            | PdfWhat::RefObj(_)
            | PdfWhat::Thread { .. } => {}
            PdfWhat::Save => {
                self.pdf_set_origin(x, y);
                self.pdf_saved.push(self.pdf_ctm);
                self.pdf_gs_feed("gsave", x, y);
            }
            PdfWhat::Restore => {
                self.pdf_set_origin(x, y);
                self.pdf_gs_feed("grestore", x, y);
                if let Some(saved) = self.pdf_saved.pop() {
                    self.pdf_ctm = saved;
                }
            }
            PdfWhat::SetMatrix(data) => {
                self.pdf_set_origin(x, y);
                let Some([a, b, c, d]) = parse_pdf_matrix(data) else {
                    return;
                };
                self.pdf_cm([a, b, c, d, 0.0, 0.0]);
                self.pdf_gs_feed(
                    &format!("{a:.6} {b:.6} {c:.6} {d:.6} 0 0 pdf_concat"),
                    x,
                    y,
                );
            }
            PdfWhat::Literal { mode, data } => {
                if mode == LiteralMode::SetOrigin {
                    self.pdf_set_origin(x, y);
                }
                if let Ok(text) = std::str::from_utf8(data) {
                    self.pdf_feed_text(text, x, y);
                }
            }
            PdfWhat::ColorStack {
                stack,
                command,
                data,
            } => {
                let index = usize::try_from(stack.max(0)).unwrap_or(0);
                while self.pdf_colors.len() <= index {
                    self.pdf_colors
                        .push((b"0 g 0 G".to_vec(), Vec::new()));
                }
                let next = match command {
                    ColorStackCommand::Set => {
                        self.pdf_colors[index].0 = data.to_vec();
                        Some(self.pdf_colors[index].0.clone())
                    }
                    ColorStackCommand::Push => {
                        let previous = self.pdf_colors[index].0.clone();
                        self.pdf_colors[index].1.push(previous);
                        self.pdf_colors[index].0 = data.to_vec();
                        Some(data.to_vec())
                    }
                    ColorStackCommand::Pop => {
                        if let Some(previous) = self.pdf_colors[index].1.pop() {
                            self.pdf_colors[index].0 = previous;
                            Some(self.pdf_colors[index].0.clone())
                        } else {
                            None
                        }
                    }
                    ColorStackCommand::Current => Some(self.pdf_colors[index].0.clone()),
                };
                if let Some(next) = next {
                    if let Ok(text) = std::str::from_utf8(&next) {
                        self.pdf_feed_text(text, x, y);
                    }
                }
            }
        }
    }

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
        let space = self.spaces.get(at).copied().unwrap_or_default();
        let found = self.scene.add_font_in(font, space);
        self.scene.ids[at] = Some(found);
        found
    }

    /// The horizontal ink shift of a letterspaced source font.
    fn shift_of(&self, font: u16) -> Scaled {
        self.sources.get(usize::from(font)).map_or(0, |source| source.shift)
    }

    /// A character at the cursor, mapped when a picture frame is open.
    ///
    /// Inside a `pgfo` frame pgf puts a glyph at the current DVI point and
    /// moves it with the picture's transformation, so the run is broken
    /// there and each glyph is placed where the transformation sends it.
    fn text_at(&mut self, font: FontId, code: u32, advance: Scaled, x: Scaled, y: Scaled) {
        let pdf_matrix = self.pdf_matrix();
        if !self.gs.in_picture() {
            if let Some(matrix) = pdf_matrix {
                self.stack_glyph(font, code, advance, x, y, Some(matrix));
            } else {
                self.glyph(font, code, advance, x, y);
            }
            return;
        }
        let (local, matrix) = self.gs.text_place(micro_gs::Point { x, y });
        let matrix = match pdf_matrix {
            Some(pdf) => affine_compose(matrix, pdf),
            None => matrix,
        };
        let keep = self.run.as_ref().map(|run| run.matrix) == Some(Some(matrix));
        if !keep {
            self.flush();
        }
        self.stack_glyph(font, code, advance, local.x, local.y, Some(matrix));
    }

    /// A shaped run: every glyph where the shaper put it, with the characters
    /// as written.
    ///
    /// Inside a picture the run is placed glyph by glyph, because a
    /// transformation is applied to each one; outside it, the word is one
    /// `Text` op whose glyphs carry their own offsets.
    fn native_word(&mut self, word: &prelum_box::Word, font: FontId, x: Scaled, y: Scaled) {
        if self.gs.in_picture() {
            let mut at = x;
            for glyph in &word.glyphs {
                self.text_at(
                    font,
                    u32::from(glyph.glyph),
                    glyph.advance,
                    at.saturating_add(glyph.x_offset),
                    y.saturating_sub(glyph.y_offset),
                );
                at = at.saturating_add(glyph.advance);
            }
            return;
        }
        self.flush();
        if word.glyphs.is_empty() {
            return;
        }
        let (program_colour, opacity) = self.current_paint();
        let mut run = Run {
            x,
            y,
            font,
            width: 0,
            glyphs: Vec::with_capacity(word.glyphs.len()),
            text: Some(word.chars.clone()),
            matrix: self.pdf_matrix(),
            colour: paint_of(program_colour),
            opacity,
        };
        for glyph in &word.glyphs {
            run.glyphs.push(PlacedGlyph {
                code: u32::from(glyph.glyph),
                advance: glyph.advance,
                x_offset: glyph.x_offset,
                y_offset: glyph.y_offset,
            });
            run.width += i64::from(glyph.advance);
        }
        self.run = Some(run);
        self.flush();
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
        let (program_colour, opacity) = self.current_paint();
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
                run.glyphs.push(PlacedGlyph {
                    code,
                    advance,
                    ..PlacedGlyph::default()
                });
                run.width += i64::from(advance);
            }
        } else {
            self.flush();
            self.run = Some(Run {
                x,
                y,
                font,
                width: i64::from(advance),
                glyphs: vec![PlacedGlyph {
                    code,
                    advance,
                    ..PlacedGlyph::default()
                }],
                text: None,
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
            text: run.text,
            matrix: run.matrix.map(Box::new),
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
        if l.kind == LeaderKind::Global {
            let (start, anchor) = if horizontal {
                (x, self.ship_x)
            } else {
                (y, self.ship_y)
            };
            let offset = start.saturating_sub(anchor);
            let mut at = anchor.saturating_add(step.saturating_mul(offset / step));
            if at < start {
                at = at.saturating_add(step);
            }
            let edge = start.saturating_add(space);
            while at.saturating_add(step) <= edge {
                self.leader_copy(&l.leader, x, y, at.saturating_sub(start), horizontal);
                at = at.saturating_add(step);
            }
            return;
        }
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
            LeaderKind::Global => unreachable!("handled above"),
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
            let (colour, opacity) = self.current_paint();
            let turn = self.pdf_matrix().map(Box::new);
            self.emit(Op::Rect {
                x,
                y,
                width,
                height,
                colour: paint_of(colour),
                turn,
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
        let (colour, opacity) = self.current_paint();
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
            turn = Some(Box::new([
                m[0],
                m[1],
                m[2],
                m[3],
                m[4] + m[0] * lx + m[2] * ly,
                m[5] + m[1] * lx + m[3] * ly,
            ]));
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
        if rule.empty {
            return;
        }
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
        if rule.empty {
            return;
        }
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

    /// A dvipdfmx `pdf:` special (`pgfsys-dvipdfmx.def`).
    ///
    /// The family has two kinds of command.  `bxobj`/`exobj`/`uxobj` and
    /// `put` define and place a form -- a box, the resources that name its
    /// paint, and its content -- which is how the driver draws a shading, a
    /// transparency group or a soft mask.  The rest (`obj`, `image`,
    /// `annot`, `bcontent`) name things no geometry depends on.
    ///
    /// `pdf:code` carries PDF operators.  The path and colour operators are
    /// PostScript's with shorter names, so the text is renamed and fed to
    /// the interpreter; `sh` is answered here, because it names a shading
    /// resource instead of carrying one.
    fn pdf_special(&mut self, rest: &[u8], x: Scaled, y: Scaled) {
        let Ok(text) = std::str::from_utf8(rest) else {
            return;
        };
        let (command, argument) = match text.split_once(' ') {
            Some((command, argument)) => (command, argument),
            None => (text, ""),
        };
        match command {
            // A form is a box, the resources that name its paint, and its
            // content; it draws only where a `uxobj` names it.
            "bxobj" => return self.pdf_begin_form(argument),
            "exobj" => return self.pdf_end_form(),
            "uxobj" => return self.pdf_place(argument, x, y),
            "put" => return self.pdf_put(argument),
            "stream" => return self.pdf_stream(argument),
            // `pdf:bcontent` opens a content block at the DVI cursor: the
            // path operators that follow are relative to it, exactly as
            // dvipdfmx reads them.  Without the move every `pdf:code` path
            // was drawn at the page's origin.
            "bcontent" => {
                self.gs.begin_content(micro_gs::Point { x, y });
                return;
            }
            "econtent" => {
                self.gs.end_content();
                return;
            }
            "btrans" => {
                if let Some(argument) = argument.strip_prefix("matrix ") {
                    let m: Vec<f64> = argument
                        .split_whitespace()
                        .filter_map(|word| word.parse().ok())
                        .collect();
                    if let [a, b, c, d, e, f] = m[..] {
                        self.gs.begin_transform([a, b, c, d, e, f]);
                    }
                }
                return;
            }
            "etrans" => {
                self.gs.end_transform();
                return;
            }
            // The driver's own colour stack.  pgf wraps a synced box in
            // `bcolor [1]`/`bcolor [0]` to force the colour to change, so
            // that xdvipdfmx's colour optimiser does not drop the box's
            // first colour operator -- and the box's paint inside that
            // pair uses the colour the pair selected.
            "bcolor" | "bc" | "begincolor" => {
                if let Some((fill, stroke)) = pdf_colour_pair(argument) {
                    self.gs.push_colour(fill, stroke);
                }
                return;
            }
            "ecolor" | "ec" | "endcolor" => {
                self.gs.pop_colour();
                return;
            }
            "code" => {}
            // `bcontent`/`econtent` bracket page content and change nothing;
            // `obj`, `image`, `annot` and the rest name things no geometry
            // depends on, so they are recorded as nothing.
            _ => return,
        }
        // `/GSn gs` selects a graphics state: its alpha is what the form
        // (or the page) is painted with.  Anything else is content.
        if command == "code" {
            if let Some(alpha) = self.pdf_alpha_of(argument) {
                match &mut self.pdf_form {
                    Some(form) => form.alpha = Some(alpha),
                    None => {
                        self.pdf_alpha = alpha;
                        self.gs.set_alpha(alpha, alpha);
                    }
                }
                return;
            }
        }
        // `<cs> cs <tint> /P scn`: select a tiling pattern.  The tile is the
        // pattern object's stream (a `pdf:stream` the put named), in
        // pattern space.
        if command == "code" {
            if let Some((name, tint)) = pattern_selection(argument) {
                let object = self
                    .pdf_patterns
                    .iter()
                    .find(|(named, _)| *named == name)
                    .map(|(_, object)| object.clone());
                if let Some(object) = object {
                    let found = self
                        .pdf_streams
                        .iter()
                        .find(|(named, _)| *named == object)
                        .map(|(_, stream)| (stream.data.clone(), stream.dict.clone()));
                    if let Some((program, Some(dict))) = found {
                        let bbox = dict.get("BBox").and_then(PdfValue::numbers);
                        let xstep = dict.get("XStep").and_then(PdfValue::num);
                        let ystep = dict.get("YStep").and_then(PdfValue::num);
                        let matrix = dict
                            .get("Matrix")
                            .and_then(PdfValue::numbers)
                            .and_then(|v| <[f64; 6]>::try_from(v.as_slice()).ok())
                            .unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
                        if let (Some(bbox), Some(xstep), Some(ystep)) = (bbox, xstep, ystep) {
                            if let Ok(bbox) = <[f64; 4]>::try_from(bbox.as_slice()) {
                                let translated = pdf_operators(&program);
                                if let Some(tiling) =
                                    self.gs.pdf_tiling(&translated, bbox, xstep, ystep, matrix, tint)
                                {
                                    self.gs.set_tiling(tiling);
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        }
        // `sh` names the shading a `pdf:put` installed rather than handing
        // its dictionary over, so it is answered here and not by the
        // interpreter, whose `shfill` takes the dictionary itself.
        if self.pdf_shade(argument) {
            return;
        }
        let program = pdf_operators(argument);
        let Walk {
            gs,
            scene,
            masks,
            form_ops,
            pdf_form,
            ..
        } = self;
        let page = Point {
            x: gs.page().x,
            y: gs.page().y,
        };
        // Content drawn while a form is open belongs to that form, as PDF
        // defines it.  Leaking it to the page left every `pdf:bxobj` whose
        // content was raw `pdf:code` empty -- transparency groups, and the
        // paint they exist to composite, ended up loose on the page.
        let ops: &mut Vec<Op> = match pdf_form {
            Some(form) => {
                form.boxed = true;
                &mut form.ops
            }
            None => &mut scene.ops,
        };
        let mut sink = PathSink {
            ops,
            masks,
            form_ops,
            page,
        };
        let at = micro_gs::Point { x, y };
        gs.feed(&program, at, &mut sink);
    }

    /// Record a `pdf:` drawing op in the form being defined, or on the page.
    ///
    /// What a form holds is written in the box's space, which is what makes
    /// it a form: it can be placed anywhere.
    fn pdf_emit(&mut self, op: Op) {
        match &mut self.pdf_form {
            Some(form) => {
                form.boxed = true;
                form.ops.push(op);
            }
            None => self.scene.ops.push(op),
        }
    }

    /// `pdf:bxobj @name width <w> height <h>`: open a form.
    ///
    /// The box is what the driver clips the form's content to.  pgf writes
    /// it as `width <w>pt height <h>pt depth <d>pt` for a shading, and as
    /// `bbox <x0> <y0> <x1> <y1>` in big points for a transparency group.
    fn pdf_begin_form(&mut self, argument: &str) {
        let words: Vec<&str> = argument.split_whitespace().collect();
        let Some(name) = words.first().and_then(|word| word.strip_prefix('@')) else {
            return;
        };
        let mut form = PdfForm::new(name);
        let mut at = 1;
        while at < words.len() {
            let keyword = words[at];
            at += 1;
            match keyword {
                "width" | "height" => {
                    let size = words.get(at).and_then(|word| parse_pt(word)).unwrap_or(0);
                    at += 1;
                    if keyword == "width" {
                        form.width = size;
                    } else {
                        form.height = size;
                    }
                }
                // A form's depth is the part of its box below the origin,
                // and pgf writes zero for every one it makes.
                "depth" => at += 1,
                "bbox" => {
                    let corners: Vec<f64> = words
                        .get(at..at + 4)
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|word| word.parse().ok())
                        .collect();
                    at += 4;
                    if let [x0, y0, x1, y1] = corners[..] {
                        form.width = sp_of(x1 - x0);
                        form.height = sp_of(y1 - y0);
                    }
                }
                _ => {}
            }
        }
        self.pdf_form = Some(form);
    }

    /// `pdf:exobj`: close the form being defined.
    fn pdf_end_form(&mut self) {
        if let Some(form) = self.pdf_form.take() {
            if !form.ops.is_empty() {
                self.pdf_forms.push(form);
            }
        }
    }

    /// `pdf:uxobj @name`: draw a form at the cursor.
    ///
    /// The driver puts the form's lower left corner at the current point,
    /// so a box written in its own space lands with its top edge `height`
    /// above the cursor.
    fn pdf_place(&mut self, argument: &str, x: Scaled, y: Scaled) {
        let name = argument.trim().trim_start_matches('@');
        let Some(index) = self
            .pdf_forms
            .iter()
            .rposition(|form| form.name == name.as_bytes())
        else {
            return;
        };
        let (height, boxed, alpha) = {
            let form = &self.pdf_forms[index];
            (form.height, form.boxed, form.alpha)
        };
        // A boxed form is placed at the cursor, through whatever content
        // transform is in force; page content the interpreter drew where it
        // belongs needs no matrix at all.
        let matrix = if boxed {
            self.gs.form_placement(
                micro_gs::Point { x, y },
                f64::from(height) / micro_gs::SP_PER_BP,
            )
        } else {
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
        };
        // An `ExtGState` selected inside the form is the form's alpha: a
        // transparency group composites at it when it is placed.
        self.pdf_emit(Op::Group {
            opacity: alpha.unwrap_or(1.0),
            matrix,
            span: SourceSpan::SYNTHETIC,
        });
        // Clone the stored form's ops straight into the destination instead
        // of materialising a temporary `Vec<Op>` copy first.
        let form = &self.pdf_forms[index];
        let target = match &mut self.pdf_form {
            Some(form) => {
                form.boxed = true;
                &mut form.ops
            }
            None => &mut self.scene.ops,
        };
        target.reserve(form.ops.len());
        target.extend(form.ops.iter().cloned());
        self.pdf_emit(Op::EndGroup {
            span: SourceSpan::SYNTHETIC,
        });
    }

    /// `pdf:put @resources << /Shading << /Sh <<...>> >> >>`: name the
    /// shadings the form's drawing will paint.
    ///
    /// Only `/Shading` changes what is drawn; a colour space or a graphics
    /// state says how a paint is composed, and the format has no image of
    /// one.
    fn pdf_put(&mut self, argument: &str) {
        let mut words = argument.splitn(2, char::is_whitespace);
        let target = words.next().unwrap_or("");
        if !target.starts_with('@') {
            return;
        }
        let Some(resources) = words.next().and_then(pdf_value) else {
            return;
        };
        // `pdf:put @pgfpatterns << /pgfpat21 @pgfpatternobject21 >>`: the
        // names a `scn` will select, and the stream each one is.
        if target == "@pgfpatterns" {
            if let PdfValue::Dict(patterns) = resources {
                for (name, value) in patterns {
                    if let PdfValue::Ref(object) = value {
                        self.pdf_patterns.push((name, object));
                    }
                }
            }
            return;
        }
        // `pdf:put @pgfextgs << /pgf@ca0.5 << /ca 0.5 >> >>`: an object
        // the driver later names in `/ExtGState`, and a `/pgf@ca0.5 gs`
        // selects.  Its entries are the graphics states with an alpha.
        if target != "@resources" {
            if let PdfValue::Dict(entries) = resources {
                for (name, state) in entries {
                    let Some(alpha) = state
                        .get("ca")
                        .or_else(|| state.get("CA"))
                        .and_then(PdfValue::num)
                    else {
                        continue;
                    };
                    let alpha = alpha.clamp(0.0, 1.0);
                    match &mut self.pdf_form {
                        Some(form) => form.gstates.push((name, alpha)),
                        None => self.pdf_gstates.push((name, alpha)),
                    }
                }
            }
            return;
        }
        let height = self.pdf_form.as_ref().map_or(0, |form| form.height);
        let shadings: &[(String, PdfValue)] = match resources.get("Shading") {
            Some(PdfValue::Dict(shadings)) => shadings,
            _ => &[],
        };
        for (name, dict) in shadings {
            let Some(paint) = pdf_paint(dict, height, &self.pdf_streams) else {
                continue;
            };
            match &mut self.pdf_form {
                Some(form) => form.shadings.push((name.clone(), paint)),
                None => self.pdf_shadings.push((name.clone(), paint)),
            }
        }
        if let Some(PdfValue::Dict(states)) = resources.get("ExtGState") {
            for (name, state) in states {
                let alpha = state
                    .get("ca")
                    .or_else(|| state.get("CA"))
                    .and_then(PdfValue::num)
                    .unwrap_or(1.0)
                    .clamp(0.0, 1.0);
                match &mut self.pdf_form {
                    Some(form) => form.gstates.push((name.clone(), alpha)),
                    None => self.pdf_gstates.push((name.clone(), alpha)),
                }
            }
        }
    }

    /// `pdf:stream @name (program) <<dict>>`: a stream the driver defines
    /// for a later resource.  A functional shading's calculator function is
    /// one, and the shading dictionary names it with `@name`.
    fn pdf_stream(&mut self, argument: &str) {
        let Some(rest) = argument.trim_start().strip_prefix('@') else {
            return;
        };
        let Some((name, rest)) = rest.split_once(char::is_whitespace) else {
            return;
        };
        let mut syntax = PdfSyntax::new(rest);
        let Some(PdfValue::Text(data)) = syntax.value() else {
            return;
        };
        let dict = syntax.value();
        self.pdf_streams
            .push((name.to_string(), PdfStream { data, dict }));
    }

    /// The alpha a `/GSn gs` selects, when the resources defined `GSn`.
    fn pdf_alpha_of(&self, argument: &str) -> Option<f64> {
        let mut words = argument.split_whitespace();
        let (Some(name), Some("gs"), None) = (words.next(), words.next(), words.next()) else {
            return None;
        };
        let name = name.strip_prefix('/')?;
        self.pdf_form
            .as_ref()
            .and_then(|form| {
                form.gstates
                    .iter()
                    .find(|(named, _)| named == name)
                    .map(|(_, alpha)| *alpha)
            })
            .or_else(|| {
                self.pdf_gstates
                    .iter()
                    .find(|(named, _)| named == name)
                    .map(|(_, alpha)| *alpha)
            })
    }

    /// `pdf:code /Sh sh`: paint the named shading over the form's box.
    ///
    /// PDF's `sh` paints a shading over the clip region, and a form's clip
    /// is its box, so the paint is exactly the box.  Returns whether the
    /// argument was one, so that any other `pdf:code` still goes to the
    /// interpreter.
    fn pdf_shade(&mut self, argument: &str) -> bool {
        let mut words = argument.split_whitespace();
        let (Some(name), Some(operator), None) = (words.next(), words.next(), words.next()) else {
            return false;
        };
        if operator != "sh" {
            return false;
        }
        let Some(name) = name.strip_prefix('/') else {
            return false;
        };
        let Some(form) = &self.pdf_form else {
            return false;
        };
        let (width, height) = (form.width, form.height);
        let named = form
            .shadings
            .iter()
            .find(|(named, _)| named == name)
            .or_else(|| self.pdf_shadings.iter().find(|(named, _)| named == name));
        let Some((_, paint)) = named else {
            return false;
        };
        match paint.clone() {
            PdfPaint::Shading(shading) => {
                let corner = |x: Scaled, y: Scaled| Point { x, y };
                self.pdf_emit(Op::Path {
                    start: corner(0, 0),
                    segments: vec![
                        Segment::Line(corner(width, 0)),
                        Segment::Line(corner(width, height)),
                        Segment::Line(corner(0, height)),
                        Segment::Close,
                    ],
                    paint: Paint::Fill,
                    colour: Colour::Gray(0),
                    width: 0,
                    dash: Vec::new(),
                    join: 0,
                    cap: 0,
                    miter: 10.0,
                    opacity: 1.0,
                    shading: Some(Box::new(shading)),
                    tiling: None,
                    blend: None,
                    mask: None,
                    span: SourceSpan::SYNTHETIC,
                });
            }
            // A functional shading was sampled into a bitmap; it paints the
            // box the same way, so the image's two edges are the box's.
            PdfPaint::Image {
                origin,
                u,
                v,
                data,
                mime,
            } => self.pdf_emit(Op::Image {
                origin,
                u,
                v,
                data,
                mime,
                interpolate: true,
                span: SourceSpan::SYNTHETIC,
            }),
        }
        true
    }

    /// A `\pdfrefximage` or XeTeX picture whatsit: place the file's bytes
    /// in the box whose dimensions the engine recorded.
    fn internal_image(&mut self, image: internal_image::Decoded<'_>, x: Scaled, y: Scaled) {
        let height = image.height.max(0);
        let depth = image.depth.max(0);
        let width = image.width.max(0);
        if width <= 0 || height.saturating_add(depth) <= 0 {
            return;
        }
        let mut data = std::sync::Arc::<[u8]>::from(image.data);
        if image.mime == "application/pdf" && image.page > 1 {
            let mut wrapped = Vec::with_capacity(data.len() + 24);
            wrapped.extend_from_slice(&data);
            wrapped.extend_from_slice(
                format!("\n%PRELUM-PAGE:{}\n", image.page).as_bytes(),
            );
            data = std::sync::Arc::from(wrapped);
        }
        let op = Op::Image {
            origin: Point {
                x,
                y: y.saturating_sub(height),
            },
            u: Point { x: width, y: 0 },
            v: Point { x: 0, y: height.saturating_add(depth) },
            data,
            mime: image.mime,
            interpolate: false,
            span: SourceSpan::SYNTHETIC,
        };
        match &mut self.pdf_form {
            Some(form) => {
                form.boxed = true;
                form.ops.push(op);
            }
            None => self.scene.ops.push(op),
        }
    }

    /// One special at the page point the walk has reached.
    ///
    /// A `ps:` special is a fragment of pgf's PostScript program.  `ps:` and
    /// `ps::` carry the same program; the second colon only asks the driver
    /// to write it at once, and the scene has no deferred output.  The
    /// special sits where `pgfo` puts the picture's origin.
    fn special(&mut self, s: &prelum_box::Special, x: Scaled, y: Scaled) {
        if let Some(what) = pdf_whatsit::decode(&s.text) {
            self.pdf_whatsit(what, x, y);
            return;
        }
        if let Some(image) = internal_image::decode(&s.text) {
            self.internal_image(image, x, y);
            return;
        }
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
        // `pdf:` is the dvipdfmx driver's syntax, and under `xetex` pgf uses
        // it: `pgfsys-dvipdfmx.def` draws a path as a `pdf:bcontent`, one
        // `pdf:code` special per PDF operator, and a `pdf:econtent`.  PDF's
        // path and colour operators are PostScript's with shorter names, so
        // the text is renamed and fed to the interpreter the `ps:` route
        // already uses (docs/02 6.3 rule 4: a special is interpreted only
        // when the scene can carry what it draws).
        if let Some(rest) = s.text.strip_prefix(b"pdf:") {
            self.pdf_special(rest, x, y);
            return;
        }
        // dvips handles `PSfile=`/`EPSfile=` itself rather than handing it
        // to the prologue: a bare special that puts a bitmap down at the
        // cursor, with no `@beginspecial` around it.
        if file_special(&s.text) {
            let Ok(text) = std::str::from_utf8(&s.text) else {
                return;
            };
            let at = micro_gs::Point { x, y };
            let (params, files, _) = special_parameters(text);
            let Walk {
                gs,
                scene,
                masks,
                form_ops,
                ..
            } = self;
            let page = Point { x: gs.page().x, y: gs.page().y };
            let mut sink = PathSink {
                ops: &mut scene.ops,
                masks,
                form_ops,
                page,
            };
            gs.move_to(at);
            for (name, value) in params {
                gs.special_param(name, value);
            }
            for (name, value) in files {
                gs.special_file(name, value);
            }
            gs.place_file(&mut sink);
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
        let (params, files, program) = special_parameters(text);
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
        for (name, value) in files {
            gs.special_file(name, value);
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
        if let Some(placement) = prelum_box::direction::place(list, setting, x, inside) {
            self.problems.add(placement.problems);
            self.hlist_directed(list, inside, baseline, setting, &placement);
            return;
        }
        self.hlist_flat(list, inside, x, baseline, setting);
    }

    /// A horizontal list that carries direction markers or inherits a
    /// right-to-left run: each node is drawn at the x the placement gives it.
    fn hlist_directed(
        &mut self,
        list: &[Node],
        inside: prelum_box::Dimensions,
        baseline: Scaled,
        setting: GlueSetting,
        placement: &prelum_box::direction::Placement,
    ) {
        for (index, node) in list.iter().enumerate() {
            let at = placement.xs[index];
            let advance = placement.advances[index];
            match node {
                Node::Glyph(g) => {
                    let font = self.font_id(g.font);
                    let shift = self.shift_of(g.font);
                    self.text_at(font, g.ch, g.dims.width, at.saturating_add(shift), baseline);
                }
                Node::Ligature(l) => {
                    let font = self.font_id(l.font);
                    let shift = self.shift_of(l.font);
                    self.text_at(font, l.ch, l.dims.width, at.saturating_add(shift), baseline);
                }
                Node::Word(w) => {
                    let font = self.font_id(w.font);
                    self.native_word(w, font, at, baseline);
                }
                Node::HList(b) => {
                    self.flush();
                    self.hlist(
                        &b.list,
                        b.dims,
                        at,
                        baseline.saturating_add(b.shift),
                        b.setting,
                    );
                }
                Node::VList(b) => {
                    self.flush();
                    self.vlist(
                        &b.list,
                        b.dims,
                        at,
                        baseline
                            .saturating_add(b.shift)
                            .saturating_sub(b.dims.height),
                        b.setting,
                    );
                }
                Node::Rule(r) => {
                    self.flush();
                    self.rule_h(r, inside, at, baseline);
                }
                Node::Glue(_) | Node::Kern(_) | Node::Math(_) => {
                    self.flush();
                }
                Node::Penalty(_)
                | Node::Ins(_)
                | Node::Mark(_)
                | Node::Write(_)
                | Node::Adjust(_)
                | Node::SavePos
                | Node::Tag(_)
                | Node::Dir(_) => {}
                Node::Leaders(l) => {
                    self.flush();
                    self.leader_copies(l, at, baseline, advance, true);
                }
                Node::Special(s) => {
                    self.flush();
                    self.special(s, at, baseline);
                }
                Node::Discretionary(d) => {
                    self.flush();
                    self.hlist(&d.replace, inside, at, baseline, setting);
                }
            }
        }
    }

    fn hlist_flat(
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
        let mut form_box = false;
        for node in list {
            if matches!(
                node,
                Node::Tag(prelum_box::BOX_RESOURCE_TAG | prelum_box::PDF_REFXFORM_TAG)
            ) {
                form_box = true;
                continue;
            }
            let box_node = matches!(node, Node::HList(_) | Node::VList(_));
            let form_start = if form_box && box_node {
                self.flush();
                Some(self.ops_len())
            } else {
                None
            };
            form_box = false;
            match node {
                Node::Glyph(g) => {
                    let font = self.font_id(g.font);
                    let shift = self.shift_of(g.font);
                    self.text_at(font, g.ch, g.dims.width, x.saturating_add(shift), baseline);
                    x = x.saturating_add(g.dims.width);
                }
                // A ligature is one glyph: the scene draws the character it
                // became, not the characters it replaced.
                Node::Ligature(l) => {
                    let font = self.font_id(l.font);
                    let shift = self.shift_of(l.font);
                    self.text_at(font, l.ch, l.dims.width, x.saturating_add(shift), baseline);
                    x = x.saturating_add(l.dims.width);
                }
                // A native word is its glyphs, each where the shaper put it;
                // the characters travel with the run so text mode can write
                // the string the author set (docs/12 7.1).
                Node::Word(w) => {
                    let font = self.font_id(w.font);
                    self.native_word(w, font, x, baseline);
                    x = x.saturating_add(w.dims.width);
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
                | Node::Tag(_)
                // A direction directive draws nothing: the direction-aware
                // walk decides the order of the runs around it.
                | Node::Dir(_) => {}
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
            if let Some(start) = form_start {
                self.flush();
                self.wrap_form(start);
            }
        }
    }

    fn wrap_form(&mut self, start: usize) {
        let group = Op::Group {
            opacity: 1.0,
            matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            span: SourceSpan::SYNTHETIC,
        };
        let end = Op::EndGroup {
            span: SourceSpan::SYNTHETIC,
        };
        let target = match &mut self.pdf_form {
            Some(form) => &mut form.ops,
            None => &mut self.scene.ops,
        };
        if start <= target.len() {
            target.insert(start, group);
            target.push(end);
        }
    }

    fn ops_len(&self) -> usize {
        match &self.pdf_form {
            Some(form) => form.ops.len(),
            None => self.scene.ops.len(),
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
        let mut form_box = false;
        for node in list {
            if matches!(
                node,
                Node::Tag(prelum_box::BOX_RESOURCE_TAG | prelum_box::PDF_REFXFORM_TAG)
            ) {
                form_box = true;
                continue;
            }
            let box_node = matches!(node, Node::HList(_) | Node::VList(_));
            let form_start = if form_box && box_node {
                self.flush();
                Some(self.ops_len())
            } else {
                None
            };
            form_box = false;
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
                // A special in a vertical list is drawn where it sits, as
                // dvips draws it: pgf places a dvipdfmx shading's form with
                // one inside a `\vbox to <height>{\vfil\special{pdf:uxobj}...}`,
                // so dropping it there leaves the shading undrawn.
                Node::Special(s) => {
                    self.flush();
                    self.special(s, x, y);
                }
                Node::Penalty(_)
                | Node::Glyph(_)
                | Node::Ligature(_)
                | Node::Word(_)
                | Node::Ins(_)
                | Node::Write(_)
                | Node::Mark(_)
                | Node::Adjust(_)
                | Node::SavePos
                | Node::Tag(_)
                | Node::Math(_)
                | Node::Dir(_) => {}
                Node::Discretionary(d) => {
                    self.flush();
                    let height = prelum_box::VList::natural(&d.replace, Scaled::MAX).height;
                    self.vlist(&d.replace, inside, x, y, setting);
                    y = y.saturating_add(height);
                }
            }
            if let Some(start) = form_start {
                self.flush();
                self.wrap_form(start);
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
