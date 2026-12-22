//! Stable op identity, scene/page digests and serializable scene patches.
//!
//! A scene is a sequence of pages, each a flat ordered list of ops ending in
//! an [`Op::PageBreak`] (except a possibly unterminated final page).  This
//! module defines:
//!
//! * [`OpId`], a deterministic identity for a drawing op within a page:
//!   page ordinal, op index within the page, source span and op fingerprint.
//! * [`Scene::diff`] / [`Patch`] / [`Patch::apply`], a serializable structural
//!   diff with page insert/remove/update/replace operations and op-level
//!   insert/remove/update operations.
//! * [`Scene::digest`], [`Scene::page_digest`] and [`Page::digest`],
//!   deterministic SHA-256 content hashes for cache keys.
//!
//! [`Scene`] equality, diff and digest cover the render-affecting structure:
//! the PostScript prologue, the font table (including code spaces), and the
//! ops including page breaks.  The PostScript interpreter state, the joined
//! prologue cache and the direction diagnostic counters are runtime state and
//! are not serialized, compared or hashed.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use prelum_input::{Digest, Memo, MemoStats, Sha256, SourceSpan};

use crate::codec::{encode_header, encode_ops, encode_page_view};
use crate::{CodeSpace, Font, Op, Page, PageSize, Scene};

/// Marker separating the three digest domains.
const SCENE_DIGEST_DOMAIN: &[u8] = b"prelum-scene:scene:v1\0";
const HEADER_DIGEST_DOMAIN: &[u8] = b"prelum-scene:header:v1\0";
const PAGE_DIGEST_DOMAIN: &[u8] = b"prelum-scene:page:v1\0";
const PAGE_VIEW_DIGEST_DOMAIN: &[u8] = b"prelum-scene:page-view:v1\0";
const PAGE_CONTENT_DIGEST_DOMAIN: &[u8] = b"prelum-scene:page-content:v1\0";

/// The largest `old_len * new_len` table the LCS diff will allocate.
const MAX_LCS_CELLS: usize = 1 << 18;

/// Stable identity of one drawing op within a page of a scene.
///
/// The identity is computed from:
///
/// * `page` — the zero-based page ordinal in the scene;
/// * `index` — the zero-based index of the op among that page's drawing ops
///   (`Page::ops`, i.e. excluding the terminating `PageBreak`);
/// * `span` — the op's source span, the tiebreak that keeps ops from
///   different source locations distinct;
/// * `hash` — a deterministic 64-bit FNV-1a fingerprint of the op's canonical
///   bytes, the tiebreak that distinguishes different contents at the same
///   position.
///
/// Two scenes that lower to the same ops at the same positions therefore get
/// the same ids, independent of process, hash-map order or wall clock.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct OpId {
    /// Zero-based page ordinal.
    pub page: u32,
    /// Zero-based op index within the page's drawing ops.
    pub index: u32,
    /// The op's source span.
    pub span: SourceSpan,
    /// A deterministic fingerprint of the op's canonical encoding.
    pub hash: u64,
}

impl OpId {
    /// The identity of `op` at `index` on `page`.
    #[must_use]
    pub fn new(page: u32, index: u32, op: &Op) -> Self {
        OpId {
            page,
            index,
            span: op.span(),
            hash: op.fingerprint(),
        }
    }

    fn key(&self) -> (u32, u32, u32, u32, u32, u64) {
        (
            self.page,
            self.index,
            self.span.source.0,
            self.span.start,
            self.span.end,
            self.hash,
        )
    }
}

impl Hash for OpId {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

impl PartialOrd for OpId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OpId {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key().cmp(&other.key())
    }
}

/// The scene-level state a patch may replace.
///
/// It is the render-affecting header of a [`Scene`]: the PostScript prologue,
/// the font table and each font's code space.
#[derive(Clone, PartialEq, Debug)]
pub struct SceneHeader {
    /// The PostScript prologue strings, in order.
    pub prologue: Vec<String>,
    /// The font table, indexed by [`crate::FontId`].
    pub fonts: Vec<Font>,
    /// The code space of each font in `fonts`, in the same order.
    pub code_spaces: Vec<CodeSpace>,
}

impl SceneHeader {
    pub(crate) fn from_scene(scene: &Scene) -> Self {
        SceneHeader {
            prologue: scene.prologue.clone(),
            fonts: scene.fonts.clone(),
            code_spaces: scene.code_spaces.clone(),
        }
    }
}

/// One whole page's ops, including its terminating `Op::PageBreak` if any.
///
/// A page slice is exactly the range of scene ops that the `Pages` iterator
/// yields for one page: drawing ops followed by the break that ended them.
/// The final page of a scene may be unterminated, in which case it has no
/// break.  Empty content is not a valid page.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct PageContent {
    /// The page's ops in order.
    pub ops: Vec<Op>,
}

impl PageContent {
    /// Copy a page slice.
    #[must_use]
    pub fn from_slice(ops: &[Op]) -> Self {
        PageContent { ops: ops.to_vec() }
    }

    /// The size carried by the page's terminating break, if it has one.
    #[must_use]
    pub fn size(&self) -> Option<PageSize> {
        match self.ops.last() {
            Some(Op::PageBreak { width, height, .. }) => Some(PageSize {
                width: *width,
                height: *height,
            }),
            _ => None,
        }
    }

    /// A deterministic digest of this page's full op list.
    #[must_use]
    pub fn digest(&self) -> Digest {
        let mut hasher = Sha256::new();
        hasher.update(PAGE_CONTENT_DIGEST_DOMAIN);
        encode_ops(&mut hasher, &self.ops);
        hasher.finish()
    }

    fn validate(&self) -> Result<(), PatchError> {
        if self.ops.is_empty() {
            return Err(PatchError::EmptyPage);
        }
        let last = self.ops.len() - 1;
        for (index, op) in self.ops.iter().enumerate() {
            if matches!(op, Op::PageBreak { .. }) && index != last {
                return Err(PatchError::MisplacedPageBreak);
            }
        }
        Ok(())
    }
}

/// One op-level change within a page.
#[derive(Clone, PartialEq, Debug)]
pub enum OpPatch {
    /// Insert `op` before the op currently at `index` (`index == len` appends).
    Insert {
        /// Index in the page's op list at the moment this change is applied.
        index: u32,
        /// The op to insert.
        op: Op,
    },
    /// Remove the op at `index`.
    Remove {
        /// Index in the page's op list at the moment this change is applied.
        index: u32,
    },
    /// Replace the op at `index` with `op`.
    Update {
        /// Index in the page's op list at the moment this change is applied.
        index: u32,
        /// The replacement op.
        op: Op,
    },
}

/// One page-level change in a scene patch.
#[derive(Clone, PartialEq, Debug)]
pub enum PagePatch {
    /// Insert a whole page before `index` (`index == page_count` appends).
    InsertPage {
        /// Page index at the moment this change is applied.
        index: u32,
        /// The inserted page.
        page: PageContent,
    },
    /// Remove the page at `index`.
    RemovePage {
        /// Page index at the moment this change is applied.
        index: u32,
    },
    /// Apply op-level changes to the page at `index`.
    UpdatePage {
        /// Page index at the moment this change is applied.
        index: u32,
        /// Sequential op changes, with indices relative to the evolving page.
        ops: Vec<OpPatch>,
    },
    /// Replace the page at `index` wholesale.
    ReplacePage {
        /// Page index at the moment this change is applied.
        index: u32,
        /// The new page.
        page: PageContent,
    },
}

/// A serializable structural difference between two scenes.
///
/// A patch applies sequentially to a scene: each page index refers to the
/// page list as it stands after the preceding change.  `header` is `Some`
/// only when the prologue, font table or code spaces changed; it replaces the
/// whole header rather than diffing it further.  `pages` is ordered by
/// ascending page position (and, within a page update, by ascending op
/// position) and is empty when all page ops are unchanged.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Patch {
    /// Replacement scene header, or `None` when it is unchanged.
    pub header: Option<SceneHeader>,
    /// Page-level changes in application order.
    pub pages: Vec<PagePatch>,
}

impl Patch {
    /// Whether this patch changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.header.is_none() && self.pages.is_empty()
    }

    /// Apply this patch to `scene`, atomically on error.
    ///
    /// A successful application reconstructs the target scene's prologue,
    /// font table, code spaces and page ops exactly.  The destination scene's
    /// PostScript interpreter and diagnostic counters are runtime state and
    /// are left alone; if the header changed, the derived prologue cache and
    /// font-id cache are invalidated.
    pub fn apply(&self, scene: &mut Scene) -> Result<(), PatchError> {
        if let Some(header) = &self.header {
            if header.fonts.len() != header.code_spaces.len() {
                return Err(PatchError::CodeSpaceMismatch);
            }
        }
        let mut pages: Vec<Vec<Op>> = page_slices(&scene.ops)
            .into_iter()
            .map(<[Op]>::to_vec)
            .collect();
        for change in &self.pages {
            match change {
                PagePatch::InsertPage { index, page } => {
                    page.validate()?;
                    let at =
                        usize::try_from(*index).map_err(|_| PatchError::PageIndexOutOfRange {
                            index: *index,
                            pages: pages.len(),
                        })?;
                    if at > pages.len() {
                        return Err(PatchError::PageIndexOutOfRange {
                            index: *index,
                            pages: pages.len(),
                        });
                    }
                    pages.insert(at, page.ops.clone());
                }
                PagePatch::RemovePage { index } => {
                    let at =
                        usize::try_from(*index).map_err(|_| PatchError::PageIndexOutOfRange {
                            index: *index,
                            pages: pages.len(),
                        })?;
                    if at >= pages.len() {
                        return Err(PatchError::PageIndexOutOfRange {
                            index: *index,
                            pages: pages.len(),
                        });
                    }
                    pages.remove(at);
                }
                PagePatch::ReplacePage { index, page } => {
                    page.validate()?;
                    let at =
                        usize::try_from(*index).map_err(|_| PatchError::PageIndexOutOfRange {
                            index: *index,
                            pages: pages.len(),
                        })?;
                    if at >= pages.len() {
                        return Err(PatchError::PageIndexOutOfRange {
                            index: *index,
                            pages: pages.len(),
                        });
                    }
                    pages[at] = page.ops.clone();
                }
                PagePatch::UpdatePage {
                    index: page_index,
                    ops,
                } => {
                    let at = usize::try_from(*page_index).map_err(|_| {
                        PatchError::PageIndexOutOfRange {
                            index: *page_index,
                            pages: pages.len(),
                        }
                    })?;
                    if at >= pages.len() {
                        return Err(PatchError::PageIndexOutOfRange {
                            index: *page_index,
                            pages: pages.len(),
                        });
                    }
                    let mut page_ops = pages[at].clone();
                    for op_change in ops {
                        match op_change {
                            OpPatch::Insert {
                                index: op_index,
                                op,
                            } => {
                                let op_at = usize::try_from(*op_index).map_err(|_| {
                                    PatchError::OpIndexOutOfRange {
                                        page: *page_index,
                                        index: *op_index,
                                        ops: page_ops.len(),
                                    }
                                })?;
                                if op_at > page_ops.len() {
                                    return Err(PatchError::OpIndexOutOfRange {
                                        page: *page_index,
                                        index: *op_index,
                                        ops: page_ops.len(),
                                    });
                                }
                                page_ops.insert(op_at, op.clone());
                            }
                            OpPatch::Remove { index: op_index } => {
                                let op_at = usize::try_from(*op_index).map_err(|_| {
                                    PatchError::OpIndexOutOfRange {
                                        page: *page_index,
                                        index: *op_index,
                                        ops: page_ops.len(),
                                    }
                                })?;
                                if op_at >= page_ops.len() {
                                    return Err(PatchError::OpIndexOutOfRange {
                                        page: *page_index,
                                        index: *op_index,
                                        ops: page_ops.len(),
                                    });
                                }
                                page_ops.remove(op_at);
                            }
                            OpPatch::Update {
                                index: op_index,
                                op,
                            } => {
                                let op_at = usize::try_from(*op_index).map_err(|_| {
                                    PatchError::OpIndexOutOfRange {
                                        page: *page_index,
                                        index: *op_index,
                                        ops: page_ops.len(),
                                    }
                                })?;
                                if op_at >= page_ops.len() {
                                    return Err(PatchError::OpIndexOutOfRange {
                                        page: *page_index,
                                        index: *op_index,
                                        ops: page_ops.len(),
                                    });
                                }
                                page_ops[op_at] = op.clone();
                            }
                        }
                    }
                    PageContent::from_slice(&page_ops).validate()?;
                    pages[at] = page_ops;
                }
            }
        }
        let mut ops = Vec::with_capacity(pages.iter().map(Vec::len).sum());
        for mut page in pages {
            ops.append(&mut page);
        }
        if let Some(header) = &self.header {
            scene.prologue = header.prologue.clone();
            scene.fonts = header.fonts.clone();
            scene.code_spaces = header.code_spaces.clone();
            scene.ids.clear();
            scene.joined_prologue.clear();
            scene.joined_prologue_dirty = true;
        }
        scene.ops = ops;
        Ok(())
    }
}

/// Why a patch could not be applied.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PatchError {
    /// A page insertion or replacement had no ops.
    EmptyPage,
    /// A `PageBreak` appeared before the end of a page's op list.
    MisplacedPageBreak,
    /// The header's code-space table did not match its font table.
    CodeSpaceMismatch,
    /// A page index was past the end of the page list.
    PageIndexOutOfRange {
        /// The rejected index.
        index: u32,
        /// How many pages existed at that point.
        pages: usize,
    },
    /// An op index was past the end of the page's op list.
    OpIndexOutOfRange {
        /// The page being updated.
        page: u32,
        /// The rejected op index.
        index: u32,
        /// How many ops the page had at that point.
        ops: usize,
    },
}

impl fmt::Display for PatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PatchError::EmptyPage => f.write_str("patch contains an empty page"),
            PatchError::MisplacedPageBreak => {
                f.write_str("page contains a PageBreak before its end")
            }
            PatchError::CodeSpaceMismatch => {
                f.write_str("header font and code-space tables differ in length")
            }
            PatchError::PageIndexOutOfRange { index, pages } => {
                write!(f, "page index {index} out of range (have {pages} pages)")
            }
            PatchError::OpIndexOutOfRange { page, index, ops } => {
                write!(
                    f,
                    "op index {index} out of range on page {page} (have {ops} ops)"
                )
            }
        }
    }
}

impl std::error::Error for PatchError {}

/// Split a scene op list into page slices, each including its terminating
/// `PageBreak` if present.  This matches `Scene::pages()` exactly.
pub(crate) fn page_slices(ops: &[Op]) -> Vec<&[Op]> {
    let mut pages = Vec::new();
    let mut start = 0;
    for (index, op) in ops.iter().enumerate() {
        if matches!(op, Op::PageBreak { .. }) {
            pages.push(&ops[start..=index]);
            start = index + 1;
        }
    }
    if start < ops.len() {
        pages.push(&ops[start..]);
    }
    pages
}

fn drawing_ops(page: &[Op]) -> &[Op] {
    match page.last() {
        Some(Op::PageBreak { .. }) => &page[..page.len() - 1],
        _ => page,
    }
}

fn index_u32(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}

/// Longest common subsequence alignment after trimming the common prefix and
/// suffix.  Returns `(old_index, new_index)` pairs in increasing order.
fn align<T, F>(old: &[T], new: &[T], equal: F) -> Vec<(usize, usize)>
where
    F: Fn(&T, &T) -> bool,
{
    let mut matches = Vec::new();
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && equal(&old[prefix], &new[prefix]) {
        matches.push((prefix, prefix));
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old.len() - prefix
        && suffix < new.len() - prefix
        && equal(&old[old.len() - 1 - suffix], &new[new.len() - 1 - suffix])
    {
        suffix += 1;
    }
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    let old_mid_len = old_end - prefix;
    let new_mid_len = new_end - prefix;
    if old_mid_len > 0
        && new_mid_len > 0
        && old_mid_len
            .checked_mul(new_mid_len)
            .is_some_and(|cells| cells <= MAX_LCS_CELLS)
    {
        let cols = new_mid_len + 1;
        let mut table = vec![0u32; (old_mid_len + 1) * cols];
        for i in (0..old_mid_len).rev() {
            for j in (0..new_mid_len).rev() {
                table[i * cols + j] = if equal(&old[prefix + i], &new[prefix + j]) {
                    table[(i + 1) * cols + j + 1] + 1
                } else {
                    table[(i + 1) * cols + j].max(table[i * cols + j + 1])
                };
            }
        }
        let mut i = 0;
        let mut j = 0;
        while i < old_mid_len && j < new_mid_len {
            if equal(&old[prefix + i], &new[prefix + j])
                && table[i * cols + j] == table[(i + 1) * cols + j + 1] + 1
            {
                matches.push((prefix + i, prefix + j));
                i += 1;
                j += 1;
            } else if table[(i + 1) * cols + j] >= table[i * cols + j + 1] {
                i += 1;
            } else {
                j += 1;
            }
        }
    }
    for k in 0..suffix {
        matches.push((old_end + k, new_end + k));
    }
    matches
}

fn emit_op_gap(
    old: &[Op],
    old_start: usize,
    old_end: usize,
    new: &[Op],
    new_start: usize,
    new_end: usize,
    changes: &mut Vec<OpPatch>,
) {
    let old_count = old_end - old_start;
    let new_count = new_end - new_start;
    let paired = old_count.min(new_count);
    let base = new_start;
    for k in 0..paired {
        let old_op = &old[old_start + k];
        let new_op = &new[new_start + k];
        if old_op != new_op {
            changes.push(OpPatch::Update {
                index: index_u32(base + k),
                op: new_op.clone(),
            });
        }
    }
    for _ in 0..(old_count - paired) {
        changes.push(OpPatch::Remove {
            index: index_u32(base + paired),
        });
    }
    for k in 0..(new_count - paired) {
        changes.push(OpPatch::Insert {
            index: index_u32(base + paired + k),
            op: new[new_start + paired + k].clone(),
        });
    }
}

fn diff_ops(old: &[Op], new: &[Op]) -> Vec<OpPatch> {
    let matches = align(old, new, |a, b| a == b);
    let mut changes = Vec::new();
    let mut old_at = 0;
    let mut new_at = 0;
    for (old_match, new_match) in matches
        .into_iter()
        .chain(std::iter::once((old.len(), new.len())))
    {
        emit_op_gap(old, old_at, old_match, new, new_at, new_match, &mut changes);
        if old_match < old.len() && new_match < new.len() {
            old_at = old_match + 1;
            new_at = new_match + 1;
        } else {
            old_at = old_match;
            new_at = new_match;
        }
    }
    changes
}

fn page_change(index: u32, old_ops: &[Op], new_ops: &[Op], changes: &mut Vec<PagePatch>) {
    let op_changes = diff_ops(old_ops, new_ops);
    if op_changes.is_empty() {
        return;
    }
    let larger = old_ops.len().max(new_ops.len());
    if larger >= 4 && op_changes.len() * 2 > larger {
        changes.push(PagePatch::ReplacePage {
            index,
            page: PageContent::from_slice(new_ops),
        });
    } else {
        changes.push(PagePatch::UpdatePage {
            index,
            ops: op_changes,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_page_gap(
    old_pages: &[&[Op]],
    old_start: usize,
    old_end: usize,
    new_pages: &[&[Op]],
    new_start: usize,
    new_end: usize,
    changes: &mut Vec<PagePatch>,
) {
    let old_count = old_end - old_start;
    let new_count = new_end - new_start;
    let paired = old_count.min(new_count);
    let base = new_start;
    for k in 0..paired {
        let old_page = old_pages[old_start + k];
        let new_page = new_pages[new_start + k];
        if old_page != new_page {
            page_change(index_u32(base + k), old_page, new_page, changes);
        }
    }
    for _ in 0..(old_count - paired) {
        changes.push(PagePatch::RemovePage {
            index: index_u32(base + paired),
        });
    }
    for k in 0..(new_count - paired) {
        changes.push(PagePatch::InsertPage {
            index: index_u32(base + paired + k),
            page: PageContent::from_slice(new_pages[new_start + paired + k]),
        });
    }
}

impl Scene {
    /// Compute the structural patch from `old` to `new`.
    ///
    /// The returned patch is empty exactly when `old == new`.  Pages whose
    /// ops (including their terminating break) are unchanged produce no page
    /// change, even when a neighbouring page is inserted or removed; a page
    /// whose ops changed produces an [`PagePatch::UpdatePage`] with op-level
    /// [`OpPatch`] changes, or a [`PagePatch::ReplacePage`] when more than half
    /// of a page of at least four ops changed.  Changes are emitted in
    /// ascending application order.
    #[must_use]
    pub fn diff(old: &Scene, new: &Scene) -> Patch {
        let old_header = SceneHeader::from_scene(old);
        let new_header = SceneHeader::from_scene(new);
        let header = if old_header == new_header {
            None
        } else {
            Some(new_header)
        };
        let old_pages = page_slices(&old.ops);
        let new_pages = page_slices(&new.ops);
        let matches = align(&old_pages, &new_pages, |a, b| a == b);
        let mut pages = Vec::new();
        let mut old_at = 0;
        let mut new_at = 0;
        for (old_match, new_match) in matches
            .into_iter()
            .chain(std::iter::once((old_pages.len(), new_pages.len())))
        {
            emit_page_gap(
                &old_pages, old_at, old_match, &new_pages, new_at, new_match, &mut pages,
            );
            if old_match < old_pages.len() && new_match < new_pages.len() {
                old_at = old_match + 1;
                new_at = new_match + 1;
            } else {
                old_at = old_match;
                new_at = new_match;
            }
        }
        Patch { header, pages }
    }

    /// Apply `patch` to this scene.
    pub fn apply_patch(&mut self, patch: &Patch) -> Result<(), PatchError> {
        patch.apply(self)
    }

    /// Deterministic SHA-256 digest of the scene header and all ops.
    ///
    /// The digest is domain-separated from page digests and covers the
    /// prologue, font table, code spaces and ops including page breaks.  It is
    /// stable across runs and targets and suitable as a cache key.
    #[must_use]
    pub fn digest(&self) -> Digest {
        let header = SceneHeader::from_scene(self);
        let mut hasher = Sha256::new();
        hasher.update(SCENE_DIGEST_DOMAIN);
        encode_header(&mut hasher, &header);
        encode_ops(&mut hasher, &self.ops);
        hasher.finish()
    }

    /// Deterministic SHA-256 digest of only the scene header (prologue, font
    /// table and code spaces).
    #[must_use]
    pub fn header_digest(&self) -> Digest {
        let header = SceneHeader::from_scene(self);
        let mut hasher = Sha256::new();
        hasher.update(HEADER_DIGEST_DOMAIN);
        encode_header(&mut hasher, &header);
        hasher.finish()
    }

    /// Deterministic SHA-256 digest of one page plus the scene header.
    ///
    /// The page digest covers the prologue, font table, code spaces and the
    /// page's full op list (including its terminating break, so page size is
    /// included).  It is suitable as a per-page writer cache key; the page's
    /// ordinal is not hashed, so identical pages at different positions share
    /// a digest.  Returns `None` when `page` is out of range.
    #[must_use]
    pub fn page_digest(&self, page: u32) -> Option<Digest> {
        let slices = page_slices(&self.ops);
        let slice = *slices.get(usize::try_from(page).ok()?)?;
        let header = SceneHeader::from_scene(self);
        let mut hasher = Sha256::new();
        hasher.update(PAGE_DIGEST_DOMAIN);
        encode_header(&mut hasher, &header);
        encode_ops(&mut hasher, slice);
        Some(hasher.finish())
    }

    /// The per-page digests of every page, in order.
    #[must_use]
    pub fn page_digests(&self) -> Vec<Digest> {
        let header = SceneHeader::from_scene(self);
        let mut base = Sha256::new();
        base.update(PAGE_DIGEST_DOMAIN);
        encode_header(&mut base, &header);
        page_slices(&self.ops)
            .into_iter()
            .map(|slice| {
                let mut hasher = base.clone();
                encode_ops(&mut hasher, slice);
                hasher.finish()
            })
            .collect()
    }

    /// The identity of the drawing op at `index` on `page`.
    ///
    /// `index` counts drawing ops of the page (`Page::ops`, excluding its
    /// terminating `PageBreak`).  Returns `None` when the page or op index is
    /// out of range.
    #[must_use]
    pub fn op_id(&self, page: u32, index: u32) -> Option<OpId> {
        let slices = page_slices(&self.ops);
        let slice = *slices.get(usize::try_from(page).ok()?)?;
        let op = drawing_ops(slice).get(usize::try_from(index).ok()?)?;
        Some(OpId::new(page, index, op))
    }

    /// The identities of every drawing op in the scene, in page order.
    #[must_use]
    pub fn op_ids(&self) -> Vec<OpId> {
        let mut ids = Vec::new();
        for (page, slice) in page_slices(&self.ops).into_iter().enumerate() {
            for (index, op) in drawing_ops(slice).iter().enumerate() {
                ids.push(OpId::new(index_u32(page), index_u32(index), op));
            }
        }
        ids
    }
}

/// A per-page writer memo keyed by [`Scene::page_digest`].
///
/// The value is shared through `Rc`, so a hit is cheap even for a rendered
/// page buffer.  A zero-capacity memo computes every call, keeping a disabled
/// cache identical to a cold render (INC-03/INC-05 follow-up).  Layout and
/// writers can keep one `PageMemo` across scenes and edits: unchanged pages
/// keep their digest and reuse the stored output while edited pages miss.
pub struct PageMemo<V> {
    memo: Memo<Rc<V>>,
}

impl<V> PageMemo<V> {
    /// A memo holding at most `capacity` rendered pages; zero disables storage.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            memo: Memo::new(capacity),
        }
    }

    /// Return the cached page output for `(scene, page)`, or run `write` on a
    /// miss and store it.  `None` means `page` is out of range.
    pub fn get_for_page(
        &mut self,
        scene: &Scene,
        page: u32,
        write: impl FnOnce() -> V,
    ) -> Option<Rc<V>> {
        let key = scene.page_digest(page)?;
        Some(self.memo.get_or_compute(key, || Rc::new(write())))
    }

    /// Counters and occupancy for warm/cold reports.
    #[must_use]
    pub fn stats(&self) -> MemoStats {
        self.memo.stats()
    }

    /// Drop cached page outputs while preserving counters.
    pub fn clear(&mut self) {
        self.memo.clear();
    }
}

impl Page<'_> {
    /// Deterministic SHA-256 digest of this page view's size and drawing ops.
    ///
    /// This covers the page content only; use [`Scene::page_digest`] when a
    /// cache key must also include the scene's fonts and prologue.
    #[must_use]
    pub fn digest(&self) -> Digest {
        let mut hasher = Sha256::new();
        hasher.update(PAGE_VIEW_DIGEST_DOMAIN);
        encode_page_view(&mut hasher, self.size, self.ops);
        hasher.finish()
    }
}
