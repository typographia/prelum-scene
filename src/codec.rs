//! Deterministic binary encoding for scenes, pages, ops and patches.
//!
//! The format is written and read in one fixed little-endian layout: integers
//! are little-endian two's complement, `f64`s are stored as their IEEE-754
//! bit patterns (so a round trip is exact, including negative zero), strings
//! and byte slices are length-prefixed UTF-8/bytes, and every enum starts
//! with a one-byte tag.  No maps or host state enter the encoding, so the
//! same value always produces the same bytes on every target.
//!
//! Encoding is infallible.  Decoding validates tags, lengths and UTF-8 and
//! rejects trailing bytes; it allocates only what the remaining input could
//! possibly contain.

use std::fmt;
use std::sync::Arc;

use prelum_input::Sha256;

use crate::{
    CodeSpace, Colour, Font, MaskShape, Op, OpId, OpPatch, PageContent, PagePatch, PageSize, Paint,
    Patch, PlacedGlyph, Point, SceneHeader, Segment, Shading, TileShape, Tiling,
};
use prelum_input::SourceSpan;

/// The magic bytes at the start of an encoded [`Patch`].
const PATCH_MAGIC: &[u8; 4] = b"PLSP";
/// The current encoded patch format version.
const PATCH_VERSION: u8 = 1;
/// Deepest nested `Op::Mask.ops` accepted by the decoder.
const MAX_OP_DEPTH: u32 = 64;

/// Why a byte slice could not be decoded.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum DecodeError {
    /// The input ended in the middle of a value.
    UnexpectedEnd,
    /// Bytes remained after a complete value was decoded.
    TrailingBytes,
    /// A boolean was encoded as a byte other than `0` or `1`.
    InvalidBool(u8),
    /// An enum tag was not one this version knows.
    InvalidTag {
        /// What kind of value carried the tag.
        kind: &'static str,
        /// The unknown tag byte.
        tag: u8,
    },
    /// A string was not valid UTF-8.
    InvalidUtf8,
    /// An image media type has no static representation in this process.
    UnsupportedMime(String),
    /// A length did not fit in the platform's `usize`.
    LengthOutOfRange,
    /// An `Op::Mask` nested more deeply than [`MAX_OP_DEPTH`].
    TooDeep,
    /// The input did not start with the patch magic.
    BadMagic,
    /// The patch format version is not supported.
    UnsupportedVersion(u8),
    /// A decoded header's code-space table did not match its font table.
    CodeSpaceMismatch,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::UnexpectedEnd => f.write_str("unexpected end of input"),
            DecodeError::TrailingBytes => f.write_str("trailing bytes after value"),
            DecodeError::InvalidBool(byte) => write!(f, "invalid boolean byte {byte}"),
            DecodeError::InvalidTag { kind, tag } => write!(f, "invalid {kind} tag {tag}"),
            DecodeError::InvalidUtf8 => f.write_str("invalid UTF-8 string"),
            DecodeError::UnsupportedMime(mime) => write!(f, "unsupported image mime type {mime:?}"),
            DecodeError::LengthOutOfRange => f.write_str("length out of range"),
            DecodeError::TooDeep => f.write_str("nested mask ops are too deep"),
            DecodeError::BadMagic => f.write_str("bad patch magic"),
            DecodeError::UnsupportedVersion(version) => {
                write!(f, "unsupported patch version {version}")
            }
            DecodeError::CodeSpaceMismatch => {
                f.write_str("font and code-space tables differ in length")
            }
        }
    }
}

impl std::error::Error for DecodeError {}

/// Anything that accepts canonical bytes: a `Vec<u8>` or a hash.
pub(crate) trait Sink {
    fn write(&mut self, bytes: &[u8]);
}

impl Sink for Vec<u8> {
    fn write(&mut self, bytes: &[u8]) {
        self.extend_from_slice(bytes);
    }
}

impl Sink for Sha256 {
    fn write(&mut self, bytes: &[u8]) {
        self.update(bytes);
    }
}

/// A deterministic 64-bit FNV-1a hasher, used for op content fingerprints.
pub(crate) struct Fnv64(u64);

impl Fnv64 {
    pub(crate) fn new() -> Self {
        Fnv64(0xcbf2_9ce4_8422_2325)
    }

    pub(crate) fn finish(self) -> u64 {
        self.0
    }
}

impl Sink for Fnv64 {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

fn put_u8<W: Sink>(w: &mut W, value: u8) {
    w.write(&[value]);
}

fn put_u16<W: Sink>(w: &mut W, value: u16) {
    w.write(&value.to_le_bytes());
}

fn put_u32<W: Sink>(w: &mut W, value: u32) {
    w.write(&value.to_le_bytes());
}

fn put_i32<W: Sink>(w: &mut W, value: i32) {
    w.write(&value.to_le_bytes());
}

fn put_u64<W: Sink>(w: &mut W, value: u64) {
    w.write(&value.to_le_bytes());
}

fn put_f64<W: Sink>(w: &mut W, value: f64) {
    put_u64(w, value.to_bits());
}

fn put_bool<W: Sink>(w: &mut W, value: bool) {
    put_u8(w, u8::from(value));
}

fn put_len<W: Sink>(w: &mut W, len: usize) {
    put_u64(w, len as u64);
}

fn put_bytes<W: Sink>(w: &mut W, bytes: &[u8]) {
    put_len(w, bytes.len());
    w.write(bytes);
}

fn put_str<W: Sink>(w: &mut W, text: &str) {
    put_bytes(w, text.as_bytes());
}

fn put_span<W: Sink>(w: &mut W, span: SourceSpan) {
    put_u32(w, span.source.0);
    put_u32(w, span.start);
    put_u32(w, span.end);
}

fn put_point<W: Sink>(w: &mut W, point: Point) {
    put_i32(w, point.x);
    put_i32(w, point.y);
}

fn put_matrix<W: Sink>(w: &mut W, matrix: [f64; 6]) {
    for value in matrix {
        put_f64(w, value);
    }
}

fn put_opt_matrix<W: Sink>(w: &mut W, matrix: Option<&[f64; 6]>) {
    match matrix {
        None => put_u8(w, 0),
        Some(matrix) => {
            put_u8(w, 1);
            put_matrix(w, *matrix);
        }
    }
}

fn put_colour<W: Sink>(w: &mut W, colour: Colour) {
    match colour {
        Colour::Gray(gray) => {
            put_u8(w, 0);
            put_u8(w, gray);
        }
        Colour::Rgb(r, g, b) => {
            put_u8(w, 1);
            put_u8(w, r);
            put_u8(w, g);
            put_u8(w, b);
        }
    }
}

fn put_paint<W: Sink>(w: &mut W, paint: Paint) {
    put_u8(
        w,
        match paint {
            Paint::Fill => 0,
            Paint::Eofill => 1,
            Paint::Stroke => 2,
        },
    );
}

fn put_segment<W: Sink>(w: &mut W, segment: &Segment) {
    match segment {
        Segment::Move(point) => {
            put_u8(w, 0);
            put_point(w, *point);
        }
        Segment::Line(point) => {
            put_u8(w, 1);
            put_point(w, *point);
        }
        Segment::Cubic {
            control1,
            control2,
            to,
        } => {
            put_u8(w, 2);
            put_point(w, *control1);
            put_point(w, *control2);
            put_point(w, *to);
        }
        Segment::Close => put_u8(w, 3),
    }
}

fn put_segments<W: Sink>(w: &mut W, segments: &[Segment]) {
    put_len(w, segments.len());
    for segment in segments {
        put_segment(w, segment);
    }
}

fn put_stops<W: Sink>(w: &mut W, stops: &[(f64, Colour)]) {
    put_len(w, stops.len());
    for (offset, colour) in stops {
        put_f64(w, *offset);
        put_colour(w, *colour);
    }
}

fn put_shading<W: Sink>(w: &mut W, shading: &Shading) {
    match shading {
        Shading::Linear { from, to, stops } => {
            put_u8(w, 0);
            put_point(w, *from);
            put_point(w, *to);
            put_stops(w, stops);
        }
        Shading::Radial {
            from,
            from_radius,
            to,
            to_radius,
            affine,
            stops,
        } => {
            put_u8(w, 1);
            put_point(w, *from);
            put_i32(w, *from_radius);
            put_point(w, *to);
            put_i32(w, *to_radius);
            put_opt_matrix(w, affine.as_deref());
            put_stops(w, stops);
        }
    }
}

fn put_opt_shading<W: Sink>(w: &mut W, shading: Option<&Shading>) {
    match shading {
        None => put_u8(w, 0),
        Some(shading) => {
            put_u8(w, 1);
            put_shading(w, shading);
        }
    }
}

fn put_tile_shape<W: Sink>(w: &mut W, shape: &TileShape) {
    put_point(w, shape.start);
    put_segments(w, &shape.segments);
    put_paint(w, shape.paint);
    put_colour(w, shape.colour);
    put_i32(w, shape.width);
    put_u8(w, shape.join);
    put_f64(w, shape.miter);
    put_f64(w, shape.opacity);
}

fn put_tiling<W: Sink>(w: &mut W, tiling: &Tiling) {
    put_point(w, tiling.bbox[0]);
    put_point(w, tiling.bbox[1]);
    put_matrix(w, tiling.matrix);
    put_i32(w, tiling.xstep);
    put_i32(w, tiling.ystep);
    put_len(w, tiling.tile.len());
    for shape in &tiling.tile {
        put_tile_shape(w, shape);
    }
    put_bool(w, tiling.pdf_space);
}

fn put_mask_shape<W: Sink>(w: &mut W, shape: &MaskShape) {
    put_point(w, shape.start);
    put_segments(w, &shape.segments);
    put_paint(w, shape.paint);
    put_colour(w, shape.colour);
    put_i32(w, shape.width);
    put_u8(w, shape.join);
    put_f64(w, shape.miter);
    put_opt_shading(w, shape.shading.as_deref());
}

fn put_glyph<W: Sink>(w: &mut W, glyph: PlacedGlyph) {
    put_u32(w, glyph.code);
    put_i32(w, glyph.advance);
    put_i32(w, glyph.x_offset);
    put_i32(w, glyph.y_offset);
}

/// Write one op in canonical form.
pub(crate) fn encode_op<W: Sink>(w: &mut W, op: &Op) {
    match op {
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
            put_u8(w, 0);
            put_i32(w, *x);
            put_i32(w, *y);
            put_i32(w, *width);
            put_i32(w, *height);
            put_colour(w, *colour);
            put_opt_matrix(w, turn.as_deref());
            put_f64(w, *opacity);
            put_span(w, *span);
        }
        Op::Image {
            origin,
            u,
            v,
            data,
            mime,
            interpolate,
            span,
        } => {
            put_u8(w, 1);
            put_point(w, *origin);
            put_point(w, *u);
            put_point(w, *v);
            put_bytes(w, data);
            put_str(w, mime);
            put_bool(w, *interpolate);
            put_span(w, *span);
        }
        Op::Path {
            start,
            segments,
            paint,
            colour,
            width,
            dash,
            join,
            cap,
            miter,
            opacity,
            shading,
            tiling,
            blend,
            mask,
            span,
        } => {
            put_u8(w, 2);
            put_point(w, *start);
            put_segments(w, segments);
            put_paint(w, *paint);
            put_colour(w, *colour);
            put_i32(w, *width);
            put_len(w, dash.len());
            for value in dash {
                put_i32(w, *value);
            }
            put_u8(w, *join);
            put_u8(w, *cap);
            put_f64(w, *miter);
            put_f64(w, *opacity);
            put_opt_shading(w, shading.as_deref());
            match tiling {
                None => put_u8(w, 0),
                Some(tiling) => {
                    put_u8(w, 1);
                    put_tiling(w, tiling);
                }
            }
            match blend {
                None => put_u8(w, 0),
                Some(blend) => {
                    put_u8(w, 1);
                    put_str(w, blend);
                }
            }
            match mask {
                None => put_u8(w, 0),
                Some(mask) => {
                    put_u8(w, 1);
                    put_u64(w, *mask);
                }
            }
            put_span(w, *span);
        }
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
            put_u8(w, 3);
            put_i32(w, *x);
            put_i32(w, *y);
            put_u16(w, font.0);
            put_i32(w, *width);
            put_len(w, glyphs.len());
            for glyph in glyphs {
                put_glyph(w, *glyph);
            }
            match text {
                None => put_u8(w, 0),
                Some(text) => {
                    put_u8(w, 1);
                    put_len(w, text.len());
                    for code in text {
                        put_u32(w, *code);
                    }
                }
            }
            put_opt_matrix(w, matrix.as_deref());
            put_colour(w, *colour);
            put_f64(w, *opacity);
            put_span(w, *span);
        }
        Op::Clip {
            start,
            segments,
            even_odd,
            span,
        } => {
            put_u8(w, 4);
            put_point(w, *start);
            put_segments(w, segments);
            put_bool(w, *even_odd);
            put_span(w, *span);
        }
        Op::Mask {
            id,
            shapes,
            ops,
            matrix,
            span,
        } => {
            put_u8(w, 5);
            put_u64(w, *id);
            put_len(w, shapes.len());
            for shape in shapes {
                put_mask_shape(w, shape);
            }
            encode_ops(w, ops);
            put_matrix(w, *matrix);
            put_span(w, *span);
        }
        Op::Group {
            opacity,
            matrix,
            span,
        } => {
            put_u8(w, 6);
            put_f64(w, *opacity);
            put_matrix(w, *matrix);
            put_span(w, *span);
        }
        Op::EndGroup { span } => {
            put_u8(w, 7);
            put_span(w, *span);
        }
        Op::Unclip { span } => {
            put_u8(w, 8);
            put_span(w, *span);
        }
        Op::PageBreak {
            width,
            height,
            span,
        } => {
            put_u8(w, 9);
            put_i32(w, *width);
            put_i32(w, *height);
            put_span(w, *span);
        }
    }
}

/// Write a length-prefixed list of ops.
pub(crate) fn encode_ops<W: Sink>(w: &mut W, ops: &[Op]) {
    put_len(w, ops.len());
    for op in ops {
        encode_op(w, op);
    }
}

fn encode_op_id<W: Sink>(w: &mut W, id: &OpId) {
    put_u32(w, id.page);
    put_u32(w, id.index);
    put_span(w, id.span);
    put_u64(w, id.hash);
}

fn encode_font<W: Sink>(w: &mut W, font: &Font) {
    put_bytes(w, &font.name);
    put_i32(w, font.size);
    put_i32(w, font.shift);
}

fn encode_code_space<W: Sink>(w: &mut W, space: CodeSpace) {
    put_u8(
        w,
        match space {
            CodeSpace::Tex => 0,
            CodeSpace::GlyphId => 1,
        },
    );
}

/// Write a scene header: prologue, font table and code spaces.
pub(crate) fn encode_header<W: Sink>(w: &mut W, header: &SceneHeader) {
    put_len(w, header.prologue.len());
    for text in &header.prologue {
        put_str(w, text);
    }
    put_len(w, header.fonts.len());
    for font in &header.fonts {
        encode_font(w, font);
    }
    put_len(w, header.code_spaces.len());
    for space in &header.code_spaces {
        encode_code_space(w, *space);
    }
}

fn encode_page_size<W: Sink>(w: &mut W, size: PageSize) {
    put_i32(w, size.width);
    put_i32(w, size.height);
}

/// Write a `Page` view: its optional size and its drawing ops.
pub(crate) fn encode_page_view<W: Sink>(w: &mut W, size: Option<PageSize>, ops: &[Op]) {
    match size {
        None => put_u8(w, 0),
        Some(size) => {
            put_u8(w, 1);
            encode_page_size(w, size);
        }
    }
    encode_ops(w, ops);
}

/// Write a page's full op list, including its terminating break if present.
pub(crate) fn encode_page_content<W: Sink>(w: &mut W, page: &PageContent) {
    encode_ops(w, &page.ops);
}

fn encode_op_patch<W: Sink>(w: &mut W, change: &OpPatch) {
    match change {
        OpPatch::Insert { index, op } => {
            put_u8(w, 0);
            put_u32(w, *index);
            encode_op(w, op);
        }
        OpPatch::Remove { index } => {
            put_u8(w, 1);
            put_u32(w, *index);
        }
        OpPatch::Update { index, op } => {
            put_u8(w, 2);
            put_u32(w, *index);
            encode_op(w, op);
        }
    }
}

fn encode_page_patch<W: Sink>(w: &mut W, change: &PagePatch) {
    match change {
        PagePatch::InsertPage { index, page } => {
            put_u8(w, 0);
            put_u32(w, *index);
            encode_page_content(w, page);
        }
        PagePatch::RemovePage { index } => {
            put_u8(w, 1);
            put_u32(w, *index);
        }
        PagePatch::UpdatePage { index, ops } => {
            put_u8(w, 2);
            put_u32(w, *index);
            put_len(w, ops.len());
            for change in ops {
                encode_op_patch(w, change);
            }
        }
        PagePatch::ReplacePage { index, page } => {
            put_u8(w, 3);
            put_u32(w, *index);
            encode_page_content(w, page);
        }
    }
}

fn encode_patch<W: Sink>(w: &mut W, patch: &Patch) {
    w.write(PATCH_MAGIC);
    put_u8(w, PATCH_VERSION);
    match &patch.header {
        None => put_u8(w, 0),
        Some(header) => {
            put_u8(w, 1);
            encode_header(w, header);
        }
    }
    put_len(w, patch.pages.len());
    for change in &patch.pages {
        encode_page_patch(w, change);
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Cursor { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    fn is_empty(&self) -> bool {
        self.pos == self.bytes.len()
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(DecodeError::LengthOutOfRange)?;
        if end > self.bytes.len() {
            return Err(DecodeError::UnexpectedEnd);
        }
        let bytes = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(bytes)
    }

    fn read_u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, DecodeError> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, DecodeError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_i32(&mut self) -> Result<i32, DecodeError> {
        let bytes = self.take(4)?;
        Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, DecodeError> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn read_f64(&mut self) -> Result<f64, DecodeError> {
        Ok(f64::from_bits(self.read_u64()?))
    }

    fn read_bool(&mut self) -> Result<bool, DecodeError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(DecodeError::InvalidBool(other)),
        }
    }

    fn read_count(&mut self, min_item_bytes: usize) -> Result<usize, DecodeError> {
        let raw = self.read_u64()?;
        let count = usize::try_from(raw).map_err(|_| DecodeError::LengthOutOfRange)?;
        let min_item_bytes = min_item_bytes.max(1);
        if count > self.remaining() / min_item_bytes {
            return Err(DecodeError::UnexpectedEnd);
        }
        Ok(count)
    }

    fn read_bytes(&mut self) -> Result<&'a [u8], DecodeError> {
        let len = self.read_count(1)?;
        self.take(len)
    }

    fn read_string(&mut self) -> Result<String, DecodeError> {
        let bytes = self.read_bytes()?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| DecodeError::InvalidUtf8)
    }

    fn read_span(&mut self) -> Result<SourceSpan, DecodeError> {
        Ok(SourceSpan::new(
            prelum_input::SourceId(self.read_u32()?),
            self.read_u32()?,
            self.read_u32()?,
        ))
    }

    fn read_point(&mut self) -> Result<Point, DecodeError> {
        Ok(Point {
            x: self.read_i32()?,
            y: self.read_i32()?,
        })
    }

    fn read_matrix(&mut self) -> Result<[f64; 6], DecodeError> {
        let mut matrix = [0.0; 6];
        for value in &mut matrix {
            *value = self.read_f64()?;
        }
        Ok(matrix)
    }

    fn read_opt_matrix(&mut self) -> Result<Option<[f64; 6]>, DecodeError> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_matrix()?)),
            other => Err(DecodeError::InvalidTag {
                kind: "optional matrix",
                tag: other,
            }),
        }
    }

    fn read_opt_boxed_matrix(&mut self) -> Result<Option<Box<[f64; 6]>>, DecodeError> {
        Ok(self.read_opt_matrix()?.map(Box::new))
    }

    fn read_colour(&mut self) -> Result<Colour, DecodeError> {
        match self.read_u8()? {
            0 => Ok(Colour::Gray(self.read_u8()?)),
            1 => Ok(Colour::Rgb(
                self.read_u8()?,
                self.read_u8()?,
                self.read_u8()?,
            )),
            other => Err(DecodeError::InvalidTag {
                kind: "colour",
                tag: other,
            }),
        }
    }

    fn read_paint(&mut self) -> Result<Paint, DecodeError> {
        match self.read_u8()? {
            0 => Ok(Paint::Fill),
            1 => Ok(Paint::Eofill),
            2 => Ok(Paint::Stroke),
            other => Err(DecodeError::InvalidTag {
                kind: "paint",
                tag: other,
            }),
        }
    }

    fn read_segment(&mut self) -> Result<Segment, DecodeError> {
        match self.read_u8()? {
            0 => Ok(Segment::Move(self.read_point()?)),
            1 => Ok(Segment::Line(self.read_point()?)),
            2 => Ok(Segment::Cubic {
                control1: self.read_point()?,
                control2: self.read_point()?,
                to: self.read_point()?,
            }),
            3 => Ok(Segment::Close),
            other => Err(DecodeError::InvalidTag {
                kind: "segment",
                tag: other,
            }),
        }
    }

    fn read_segments(&mut self) -> Result<Vec<Segment>, DecodeError> {
        let count = self.read_count(1)?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.read_segment()?);
        }
        Ok(out)
    }

    fn read_stops(&mut self) -> Result<Vec<(f64, Colour)>, DecodeError> {
        let count = self.read_count(9)?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push((self.read_f64()?, self.read_colour()?));
        }
        Ok(out)
    }

    fn read_shading(&mut self) -> Result<Shading, DecodeError> {
        match self.read_u8()? {
            0 => Ok(Shading::Linear {
                from: self.read_point()?,
                to: self.read_point()?,
                stops: self.read_stops()?,
            }),
            1 => Ok(Shading::Radial {
                from: self.read_point()?,
                from_radius: self.read_i32()?,
                to: self.read_point()?,
                to_radius: self.read_i32()?,
                affine: self.read_opt_boxed_matrix()?,
                stops: self.read_stops()?,
            }),
            other => Err(DecodeError::InvalidTag {
                kind: "shading",
                tag: other,
            }),
        }
    }

    fn read_opt_shading(&mut self) -> Result<Option<Box<Shading>>, DecodeError> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(Box::new(self.read_shading()?))),
            other => Err(DecodeError::InvalidTag {
                kind: "optional shading",
                tag: other,
            }),
        }
    }

    fn read_tile_shape(&mut self) -> Result<TileShape, DecodeError> {
        Ok(TileShape {
            start: self.read_point()?,
            segments: self.read_segments()?,
            paint: self.read_paint()?,
            colour: self.read_colour()?,
            width: self.read_i32()?,
            join: self.read_u8()?,
            miter: self.read_f64()?,
            opacity: self.read_f64()?,
        })
    }

    fn read_tiling(&mut self) -> Result<Tiling, DecodeError> {
        let bbox = [self.read_point()?, self.read_point()?];
        let matrix = self.read_matrix()?;
        let xstep = self.read_i32()?;
        let ystep = self.read_i32()?;
        let count = self.read_count(1)?;
        let mut tile = Vec::with_capacity(count);
        for _ in 0..count {
            tile.push(self.read_tile_shape()?);
        }
        let pdf_space = self.read_bool()?;
        Ok(Tiling {
            bbox,
            matrix,
            xstep,
            ystep,
            tile,
            pdf_space,
        })
    }

    fn read_mask_shape(&mut self) -> Result<MaskShape, DecodeError> {
        Ok(MaskShape {
            start: self.read_point()?,
            segments: self.read_segments()?,
            paint: self.read_paint()?,
            colour: self.read_colour()?,
            width: self.read_i32()?,
            join: self.read_u8()?,
            miter: self.read_f64()?,
            shading: self.read_opt_shading()?,
        })
    }

    fn read_glyph(&mut self) -> Result<PlacedGlyph, DecodeError> {
        Ok(PlacedGlyph {
            code: self.read_u32()?,
            advance: self.read_i32()?,
            x_offset: self.read_i32()?,
            y_offset: self.read_i32()?,
        })
    }

    fn read_ops(&mut self, depth: u32) -> Result<Vec<Op>, DecodeError> {
        let count = self.read_count(1)?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.read_op(depth)?);
        }
        Ok(out)
    }

    fn read_op(&mut self, depth: u32) -> Result<Op, DecodeError> {
        if depth > MAX_OP_DEPTH {
            return Err(DecodeError::TooDeep);
        }
        let tag = self.read_u8()?;
        Ok(match tag {
            0 => Op::Rect {
                x: self.read_i32()?,
                y: self.read_i32()?,
                width: self.read_i32()?,
                height: self.read_i32()?,
                colour: self.read_colour()?,
                turn: self.read_opt_boxed_matrix()?,
                opacity: self.read_f64()?,
                span: self.read_span()?,
            },
            1 => Op::Image {
                origin: self.read_point()?,
                u: self.read_point()?,
                v: self.read_point()?,
                data: Arc::from(self.read_bytes()?),
                mime: self.read_mime()?,
                interpolate: self.read_bool()?,
                span: self.read_span()?,
            },
            2 => Op::Path {
                start: self.read_point()?,
                segments: self.read_segments()?,
                paint: self.read_paint()?,
                colour: self.read_colour()?,
                width: self.read_i32()?,
                dash: {
                    let count = self.read_count(4)?;
                    let mut dash = Vec::with_capacity(count);
                    for _ in 0..count {
                        dash.push(self.read_i32()?);
                    }
                    dash
                },
                join: self.read_u8()?,
                cap: self.read_u8()?,
                miter: self.read_f64()?,
                opacity: self.read_f64()?,
                shading: self.read_opt_shading()?,
                tiling: match self.read_u8()? {
                    0 => None,
                    1 => Some(Box::new(self.read_tiling()?)),
                    other => {
                        return Err(DecodeError::InvalidTag {
                            kind: "optional tiling",
                            tag: other,
                        })
                    }
                },
                blend: match self.read_u8()? {
                    0 => None,
                    1 => Some(self.read_string()?),
                    other => {
                        return Err(DecodeError::InvalidTag {
                            kind: "optional blend",
                            tag: other,
                        })
                    }
                },
                mask: match self.read_u8()? {
                    0 => None,
                    1 => Some(self.read_u64()?),
                    other => {
                        return Err(DecodeError::InvalidTag {
                            kind: "optional mask",
                            tag: other,
                        })
                    }
                },
                span: self.read_span()?,
            },
            3 => {
                let x = self.read_i32()?;
                let y = self.read_i32()?;
                let font = crate::FontId(self.read_u16()?);
                let width = self.read_i32()?;
                let count = self.read_count(16)?;
                let mut glyphs = Vec::with_capacity(count);
                for _ in 0..count {
                    glyphs.push(self.read_glyph()?);
                }
                let text = match self.read_u8()? {
                    0 => None,
                    1 => {
                        let count = self.read_count(4)?;
                        let mut text = Vec::with_capacity(count);
                        for _ in 0..count {
                            text.push(self.read_u32()?);
                        }
                        Some(text)
                    }
                    other => {
                        return Err(DecodeError::InvalidTag {
                            kind: "optional text",
                            tag: other,
                        })
                    }
                };
                Op::Text {
                    x,
                    y,
                    font,
                    width,
                    glyphs,
                    text,
                    matrix: self.read_opt_boxed_matrix()?,
                    colour: self.read_colour()?,
                    opacity: self.read_f64()?,
                    span: self.read_span()?,
                }
            }
            4 => Op::Clip {
                start: self.read_point()?,
                segments: self.read_segments()?,
                even_odd: self.read_bool()?,
                span: self.read_span()?,
            },
            5 => {
                let id = self.read_u64()?;
                let count = self.read_count(1)?;
                let mut shapes = Vec::with_capacity(count);
                for _ in 0..count {
                    shapes.push(self.read_mask_shape()?);
                }
                Op::Mask {
                    id,
                    shapes,
                    ops: self.read_ops(depth + 1)?,
                    matrix: self.read_matrix()?,
                    span: self.read_span()?,
                }
            }
            6 => Op::Group {
                opacity: self.read_f64()?,
                matrix: self.read_matrix()?,
                span: self.read_span()?,
            },
            7 => Op::EndGroup {
                span: self.read_span()?,
            },
            8 => Op::Unclip {
                span: self.read_span()?,
            },
            9 => Op::PageBreak {
                width: self.read_i32()?,
                height: self.read_i32()?,
                span: self.read_span()?,
            },
            other => {
                return Err(DecodeError::InvalidTag {
                    kind: "op",
                    tag: other,
                })
            }
        })
    }

    fn read_mime(&mut self) -> Result<&'static str, DecodeError> {
        let mime = self.read_string()?;
        match mime.as_str() {
            "image/png" => Ok("image/png"),
            "image/jpeg" => Ok("image/jpeg"),
            "image/jpg" => Ok("image/jpg"),
            "image/pjpeg" => Ok("image/pjpeg"),
            "image/gif" => Ok("image/gif"),
            "image/webp" => Ok("image/webp"),
            "image/bmp" => Ok("image/bmp"),
            "application/pdf" => Ok("application/pdf"),
            other => Err(DecodeError::UnsupportedMime(other.to_owned())),
        }
    }

    fn read_font(&mut self) -> Result<Font, DecodeError> {
        Ok(Font {
            name: self.read_bytes()?.to_vec().into_boxed_slice(),
            size: self.read_i32()?,
            shift: self.read_i32()?,
        })
    }

    fn read_code_space(&mut self) -> Result<CodeSpace, DecodeError> {
        match self.read_u8()? {
            0 => Ok(CodeSpace::Tex),
            1 => Ok(CodeSpace::GlyphId),
            other => Err(DecodeError::InvalidTag {
                kind: "code space",
                tag: other,
            }),
        }
    }

    fn read_header(&mut self) -> Result<SceneHeader, DecodeError> {
        let count = self.read_count(8)?;
        let mut prologue = Vec::with_capacity(count);
        for _ in 0..count {
            prologue.push(self.read_string()?);
        }
        let count = self.read_count(1)?;
        let mut fonts = Vec::with_capacity(count);
        for _ in 0..count {
            fonts.push(self.read_font()?);
        }
        let count = self.read_count(1)?;
        let mut code_spaces = Vec::with_capacity(count);
        for _ in 0..count {
            code_spaces.push(self.read_code_space()?);
        }
        if fonts.len() != code_spaces.len() {
            return Err(DecodeError::CodeSpaceMismatch);
        }
        Ok(SceneHeader {
            prologue,
            fonts,
            code_spaces,
        })
    }

    fn read_page_content(&mut self) -> Result<PageContent, DecodeError> {
        let ops = self.read_ops(0)?;
        Ok(PageContent { ops })
    }

    fn read_op_patch(&mut self) -> Result<OpPatch, DecodeError> {
        match self.read_u8()? {
            0 => Ok(OpPatch::Insert {
                index: self.read_u32()?,
                op: self.read_op(0)?,
            }),
            1 => Ok(OpPatch::Remove {
                index: self.read_u32()?,
            }),
            2 => Ok(OpPatch::Update {
                index: self.read_u32()?,
                op: self.read_op(0)?,
            }),
            other => Err(DecodeError::InvalidTag {
                kind: "op patch",
                tag: other,
            }),
        }
    }

    fn read_page_patch(&mut self) -> Result<PagePatch, DecodeError> {
        match self.read_u8()? {
            0 => Ok(PagePatch::InsertPage {
                index: self.read_u32()?,
                page: self.read_page_content()?,
            }),
            1 => Ok(PagePatch::RemovePage {
                index: self.read_u32()?,
            }),
            2 => {
                let index = self.read_u32()?;
                let count = self.read_count(1)?;
                let mut ops = Vec::with_capacity(count);
                for _ in 0..count {
                    ops.push(self.read_op_patch()?);
                }
                Ok(PagePatch::UpdatePage { index, ops })
            }
            3 => Ok(PagePatch::ReplacePage {
                index: self.read_u32()?,
                page: self.read_page_content()?,
            }),
            other => Err(DecodeError::InvalidTag {
                kind: "page patch",
                tag: other,
            }),
        }
    }

    fn read_patch(&mut self) -> Result<Patch, DecodeError> {
        if self.take(4)? != PATCH_MAGIC {
            return Err(DecodeError::BadMagic);
        }
        let version = self.read_u8()?;
        if version != PATCH_VERSION {
            return Err(DecodeError::UnsupportedVersion(version));
        }
        let header = match self.read_u8()? {
            0 => None,
            1 => Some(self.read_header()?),
            other => {
                return Err(DecodeError::InvalidTag {
                    kind: "optional header",
                    tag: other,
                })
            }
        };
        let count = self.read_count(1)?;
        let mut pages = Vec::with_capacity(count);
        for _ in 0..count {
            pages.push(self.read_page_patch()?);
        }
        Ok(Patch { header, pages })
    }
}

impl Op {
    /// Encode this op in the canonical byte format.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        encode_op(&mut out, self);
        out
    }

    /// Decode one op, rejecting malformed or trailing bytes.
    ///
    /// Image ops carry a `&'static str` media type; the decoder recognises
    /// the media types the scene lowers (`image/png`, `image/jpeg`,
    /// `image/jpg`, `image/pjpeg`, `image/gif`, `image/webp`, `image/bmp`,
    /// `application/pdf`) and returns [`DecodeError::UnsupportedMime`] for
    /// any other value.
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut cursor = Cursor::new(bytes);
        let op = cursor.read_op(0)?;
        if !cursor.is_empty() {
            return Err(DecodeError::TrailingBytes);
        }
        Ok(op)
    }

    /// Alias for [`Op::encode`].
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        self.encode()
    }

    /// Alias for [`Op::decode`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        Self::decode(bytes)
    }

    /// A deterministic 64-bit FNV-1a fingerprint of this op's canonical bytes.
    ///
    /// The fingerprint is a cheap identity tiebreak, not a collision-resistant
    /// content digest; use [`crate::Scene::digest`] for content addressing.
    #[must_use]
    pub fn fingerprint(&self) -> u64 {
        let mut hasher = Fnv64::new();
        encode_op(&mut hasher, self);
        hasher.finish()
    }
}

impl OpId {
    /// Encode this identity as fixed 28 bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        encode_op_id(&mut out, self);
        out
    }

    /// Decode an identity written by [`OpId::encode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut cursor = Cursor::new(bytes);
        let id = OpId {
            page: cursor.read_u32()?,
            index: cursor.read_u32()?,
            span: cursor.read_span()?,
            hash: cursor.read_u64()?,
        };
        if !cursor.is_empty() {
            return Err(DecodeError::TrailingBytes);
        }
        Ok(id)
    }

    /// Alias for [`OpId::encode`].
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        self.encode()
    }

    /// Alias for [`OpId::decode`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        Self::decode(bytes)
    }
}

impl PageContent {
    /// Encode this page's full op list.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        encode_page_content(&mut out, self);
        out
    }

    /// Decode a page's full op list.
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut cursor = Cursor::new(bytes);
        let page = cursor.read_page_content()?;
        if !cursor.is_empty() {
            return Err(DecodeError::TrailingBytes);
        }
        Ok(page)
    }
}

impl SceneHeader {
    /// Encode this header (prologue, fonts and code spaces).
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        encode_header(&mut out, self);
        out
    }

    /// Decode a header written by [`SceneHeader::encode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut cursor = Cursor::new(bytes);
        let header = cursor.read_header()?;
        if !cursor.is_empty() {
            return Err(DecodeError::TrailingBytes);
        }
        Ok(header)
    }
}

impl Patch {
    /// Encode this patch in the canonical deterministic byte format.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        encode_patch(&mut out, self);
        out
    }

    /// Decode a patch written by [`Patch::encode`].
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut cursor = Cursor::new(bytes);
        let patch = cursor.read_patch()?;
        if !cursor.is_empty() {
            return Err(DecodeError::TrailingBytes);
        }
        Ok(patch)
    }

    /// Alias for [`Patch::encode`].
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        self.encode()
    }

    /// Alias for [`Patch::decode`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        Self::decode(bytes)
    }
}
