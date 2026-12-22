//! Diff, patch, identity, digest and serialization tests for `prelum-scene`.

use std::rc::Rc;
use std::sync::Arc;

use prelum_input::{SourceId, SourceSpan};
use prelum_scene::{
    CodeSpace, Colour, DecodeError, Font, FontId, MaskShape, Op, OpId, OpPatch, PageContent,
    PageMemo, PagePatch, Paint, Patch, PatchError, PlacedGlyph, Point, Scene, SceneHeader, Segment,
    Shading, TileShape, Tiling,
};

const PT: i32 = 65_536;

fn span(mark: u32) -> SourceSpan {
    SourceSpan::new(SourceId(1), mark, mark + 3)
}

fn rect(x: i32, y: i32, width: i32, height: i32, mark: u32) -> Op {
    Op::Rect {
        x,
        y,
        width,
        height,
        colour: Colour::Gray(0),
        turn: None,
        opacity: 1.0,
        span: span(mark),
    }
}

fn text(x: i32, y: i32, code: u32, mark: u32) -> Op {
    Op::Text {
        x,
        y,
        font: FontId(0),
        width: PT,
        glyphs: vec![PlacedGlyph {
            code,
            advance: PT,
            x_offset: 0,
            y_offset: 0,
        }],
        text: Some(vec![code]),
        matrix: None,
        colour: Colour::Gray(0),
        opacity: 1.0,
        span: span(mark),
    }
}

fn page_break(width: i32, height: i32) -> Op {
    Op::PageBreak {
        width,
        height,
        span: SourceSpan::SYNTHETIC,
    }
}

fn font(name: &str, size: i32) -> Font {
    Font {
        name: name.as_bytes().to_vec().into_boxed_slice(),
        size,
        shift: 0,
    }
}

fn default_font() -> Font {
    font("cmr10", 10 * PT)
}

fn build_scene(prologue: &[&str], fonts: &[(Font, CodeSpace)], pages: &[Vec<Op>]) -> Scene {
    let mut scene = Scene::default();
    for text in prologue {
        scene.prologue(text);
    }
    for (font, space) in fonts {
        scene.add_font_in(font.clone(), *space);
    }
    for ops in pages {
        for op in ops {
            scene.push(op.clone());
        }
        scene.push(page_break(40 * PT, 50 * PT));
    }
    scene
}

fn simple_scene(pages: &[Vec<Op>]) -> Scene {
    build_scene(&[], &[(default_font(), CodeSpace::Tex)], pages)
}

fn gradient_path(mark: u32) -> Op {
    Op::Path {
        start: Point { x: 0, y: 0 },
        segments: vec![
            Segment::Move(Point { x: 0, y: 0 }),
            Segment::Line(Point { x: 10 * PT, y: 0 }),
            Segment::Line(Point {
                x: 10 * PT,
                y: 10 * PT,
            }),
            Segment::Close,
        ],
        paint: Paint::Fill,
        colour: Colour::Rgb(10, 20, 30),
        width: 2,
        dash: vec![3, 4],
        join: 1,
        cap: 2,
        miter: 4.5,
        opacity: 0.5,
        shading: Some(Box::new(Shading::Linear {
            from: Point { x: 0, y: 0 },
            to: Point {
                x: 10 * PT,
                y: 10 * PT,
            },
            stops: vec![(0.0, Colour::Gray(0)), (1.0, Colour::Rgb(255, 0, 0))],
        })),
        tiling: Some(Box::new(Tiling {
            bbox: [
                Point { x: 0, y: 0 },
                Point {
                    x: 5 * PT,
                    y: 5 * PT,
                },
            ],
            matrix: [1.0, 0.0, 0.0, 1.0, 0.125, -0.25],
            xstep: 5 * PT,
            ystep: 5 * PT,
            tile: vec![TileShape {
                start: Point { x: 0, y: 0 },
                segments: vec![
                    Segment::Move(Point { x: 0, y: 0 }),
                    Segment::Cubic {
                        control1: Point { x: 1, y: 2 },
                        control2: Point { x: 3, y: 4 },
                        to: Point { x: 5, y: 6 },
                    },
                    Segment::Close,
                ],
                paint: Paint::Stroke,
                colour: Colour::Gray(200),
                width: 3,
                join: 2,
                miter: 8.0,
                opacity: 0.75,
            }],
            pdf_space: true,
        })),
        blend: Some("Multiply".to_string()),
        mask: Some(7),
        span: span(mark),
    }
}

fn mask_op(mark: u32) -> Op {
    Op::Mask {
        id: 42,
        shapes: vec![MaskShape {
            start: Point { x: 0, y: 0 },
            segments: vec![
                Segment::Move(Point { x: 0, y: 0 }),
                Segment::Line(Point { x: 20, y: 0 }),
                Segment::Close,
            ],
            paint: Paint::Stroke,
            colour: Colour::Gray(128),
            width: 2,
            join: 1,
            miter: 10.0,
            shading: Some(Box::new(Shading::Radial {
                from: Point { x: 0, y: 0 },
                from_radius: 0,
                to: Point { x: 5, y: 5 },
                to_radius: 10,
                affine: Some(Box::new([1.0, 0.0, 0.0, 1.0, 0.5, 0.25])),
                stops: vec![
                    (0.0, Colour::Rgb(0, 0, 0)),
                    (0.5, Colour::Gray(128)),
                    (1.0, Colour::Rgb(255, 255, 255)),
                ],
            })),
        }],
        ops: vec![rect(1, 2, 3, 4, mark + 1), text(5, 6, 7, mark + 2)],
        matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        span: span(mark),
    }
}

fn image_op(mark: u32) -> Op {
    let data: Arc<[u8]> = b"\x89PNG\r\n\x1a\nfake-image".to_vec().into();
    Op::Image {
        origin: Point { x: 1, y: 2 },
        u: Point { x: 10, y: 0 },
        v: Point { x: 0, y: 10 },
        data,
        mime: "image/png",
        interpolate: true,
        span: span(mark),
    }
}

fn clip_op(mark: u32) -> Op {
    Op::Clip {
        start: Point { x: 0, y: 0 },
        segments: vec![
            Segment::Move(Point { x: 0, y: 0 }),
            Segment::Line(Point { x: 10, y: 0 }),
            Segment::Line(Point { x: 10, y: 10 }),
            Segment::Close,
        ],
        even_odd: true,
        span: span(mark),
    }
}

fn group_ops(mark: u32) -> Vec<Op> {
    vec![
        Op::Group {
            opacity: 0.25,
            matrix: [1.0, 0.0, 0.0, 1.0, 2.0, 3.0],
            span: span(mark),
        },
        rect(0, 0, PT, PT, mark + 1),
        Op::EndGroup {
            span: span(mark + 2),
        },
    ]
}

#[test]
fn empty_patch_iff_scenes_are_equal() {
    let pages = vec![vec![rect(0, 0, PT, PT, 1), text(0, PT, 65, 4)]];
    let fonts = vec![
        (default_font(), CodeSpace::Tex),
        (font("cmti10", 10 * PT), CodeSpace::GlyphId),
    ];
    let a = build_scene(&["define /x 1 def"], &fonts, &pages);
    let b = build_scene(&["define /x 1 def"], &fonts, &pages);
    assert_eq!(a, b);
    let patch = Scene::diff(&a, &b);
    assert!(patch.is_empty());
    assert!(patch.header.is_none());
    assert!(patch.pages.is_empty());
    let bytes = patch.encode();
    assert_eq!(Patch::decode(&bytes), Ok(patch.clone()));
    assert_eq!(patch.to_bytes(), bytes);
    assert_eq!(Patch::from_bytes(&bytes), Ok(patch));
    assert!(
        bytes.len() <= 32,
        "empty patch is small: {} bytes",
        bytes.len()
    );

    let mut applied = build_scene(&["define /x 1 def"], &fonts, &pages);
    applied
        .apply_patch(&Patch::default())
        .expect("empty patch applies");
    assert_eq!(applied, a);

    let different_ops = build_scene(
        &["define /x 1 def"],
        &fonts,
        &[vec![rect(0, 0, PT, PT, 9), text(0, PT, 65, 4)]],
    );
    assert_ne!(a, different_ops);
    assert!(!Scene::diff(&a, &different_ops).is_empty());

    let different_prologue = build_scene(&["define /x 2 def"], &fonts, &pages);
    assert_ne!(a, different_prologue);
    assert!(Scene::diff(&a, &different_prologue).header.is_some());

    let different_fonts = build_scene(
        &["define /x 1 def"],
        &[
            (font("cmr10", 11 * PT), CodeSpace::Tex),
            (font("cmti10", 10 * PT), CodeSpace::GlyphId),
        ],
        &pages,
    );
    assert_ne!(a, different_fonts);
    assert!(Scene::diff(&a, &different_fonts).header.is_some());

    let different_spaces = build_scene(
        &["define /x 1 def"],
        &[
            (default_font(), CodeSpace::GlyphId),
            (font("cmti10", 10 * PT), CodeSpace::GlyphId),
        ],
        &pages,
    );
    assert_ne!(a, different_spaces);
    assert!(Scene::diff(&a, &different_spaces).header.is_some());

    let different_break = build_scene(
        &["define /x 1 def"],
        &fonts,
        &[vec![rect(0, 0, PT, PT, 1), text(0, PT, 65, 4)]],
    );
    let ops = different_break.ops().to_vec();
    let mut rebuilt = Scene::default();
    rebuilt.prologue("define /x 1 def");
    for (font, space) in &fonts {
        rebuilt.add_font_in(font.clone(), *space);
    }
    for op in &ops[..ops.len() - 1] {
        rebuilt.push(op.clone());
    }
    rebuilt.push(page_break(99, 123));
    assert_ne!(a, rebuilt);
    assert!(!Scene::diff(&a, &rebuilt).is_empty());
    let mut applied = build_scene(&["define /x 1 def"], &fonts, &pages);
    applied
        .apply_patch(&Scene::diff(&applied, &rebuilt))
        .expect("break diff applies");
    assert_eq!(applied, rebuilt);
}

#[test]
fn single_page_insert_remove_update_diff_apply() {
    let a = rect(0, 0, PT, PT, 0);
    let b = text(0, PT, 65, 3);
    let c = rect(PT, PT, 2 * PT, PT, 6);
    let old = simple_scene(&[vec![a.clone(), b.clone(), c.clone()]]);

    let b_changed = text(0, PT, 66, 3);
    let inserted = rect(5, 5, 5, 5, 9);
    let new = simple_scene(&[vec![
        a.clone(),
        b_changed.clone(),
        inserted.clone(),
        c.clone(),
    ]]);
    let patch = Scene::diff(&old, &new);
    assert!(patch.header.is_none());
    assert_eq!(patch.pages.len(), 1);
    match &patch.pages[0] {
        PagePatch::UpdatePage { index: 0, ops } => {
            assert_eq!(
                ops,
                &vec![
                    OpPatch::Update {
                        index: 1,
                        op: b_changed.clone(),
                    },
                    OpPatch::Insert {
                        index: 2,
                        op: inserted.clone(),
                    },
                ]
            );
        }
        other => panic!("expected UpdatePage, got {other:?}"),
    }
    let bytes = patch.encode();
    assert_eq!(bytes, Scene::diff(&old, &new).encode());
    assert_eq!(Patch::decode(&bytes), Ok(patch.clone()));
    let decoded = Patch::decode(&bytes).expect("decodes");
    let mut applied = simple_scene(&[vec![a.clone(), b.clone(), c.clone()]]);
    decoded.apply(&mut applied).expect("apply update page");
    assert_eq!(applied, new);

    let shorter = simple_scene(&[vec![b.clone(), c.clone()]]);
    let patch = Scene::diff(&old, &shorter);
    match &patch.pages[..] {
        [PagePatch::UpdatePage { index: 0, ops }] => {
            assert_eq!(ops, &vec![OpPatch::Remove { index: 0 }]);
        }
        other => panic!("expected one Remove op patch, got {other:?}"),
    }
    let mut applied = simple_scene(&[vec![a, b, c]]);
    applied.apply_patch(&patch).expect("apply remove op");
    assert_eq!(applied, shorter);

    let with_extra = simple_scene(&[vec![
        text(0, PT, 65, 3),
        rect(PT, PT, 2 * PT, PT, 6),
        rect(9, 9, 9, 9, 12),
    ]]);
    let patch = Scene::diff(&shorter, &with_extra);
    match &patch.pages[..] {
        [PagePatch::UpdatePage { index: 0, ops }] => {
            assert_eq!(
                ops,
                &vec![OpPatch::Insert {
                    index: 2,
                    op: rect(9, 9, 9, 9, 12),
                }]
            );
        }
        other => panic!("expected one Insert op patch, got {other:?}"),
    }
    let mut applied = simple_scene(&[vec![text(0, PT, 65, 3), rect(PT, PT, 2 * PT, PT, 6)]]);
    applied.apply_patch(&patch).expect("apply insert op");
    assert_eq!(applied, with_extra);
}

#[test]
fn multi_page_unchanged_pages_produce_no_page_patch() {
    let p0 = vec![rect(0, 0, PT, PT, 0)];
    let p1 = vec![text(0, 0, 65, 3), rect(0, PT, PT, PT, 6)];
    let p2 = vec![rect(PT, PT, PT, PT, 9)];
    let old = simple_scene(&[p0.clone(), p1.clone(), p2.clone()]);

    let inserted_page = vec![text(5, 5, 7, 12)];
    let with_insert = simple_scene(&[p0.clone(), inserted_page.clone(), p1.clone(), p2.clone()]);
    let patch = Scene::diff(&old, &with_insert);
    assert_eq!(
        patch.pages,
        vec![PagePatch::InsertPage {
            index: 1,
            page: PageContent::from_slice(&[
                inserted_page[0].clone(),
                page_break(40 * PT, 50 * PT),
            ]),
        }]
    );
    assert!(
        !patch.pages.iter().any(|change| matches!(
            change,
            PagePatch::UpdatePage { .. } | PagePatch::ReplacePage { .. }
        )),
        "shifted unchanged pages are not touched: {patch:?}"
    );
    let mut applied = simple_scene(&[p0.clone(), p1.clone(), p2.clone()]);
    applied.apply_patch(&patch).expect("insert page");
    assert_eq!(applied, with_insert);

    let without_middle = simple_scene(&[p0.clone(), p2.clone()]);
    let patch = Scene::diff(&old, &without_middle);
    assert_eq!(patch.pages, vec![PagePatch::RemovePage { index: 1 }]);
    let mut applied = simple_scene(&[p0.clone(), p1.clone(), p2.clone()]);
    applied.apply_patch(&patch).expect("remove page");
    assert_eq!(applied, without_middle);

    let changed_p1 = vec![text(0, 0, 66, 3), rect(0, PT, PT, PT, 6)];
    let with_change = simple_scene(&[p0.clone(), changed_p1, p2.clone()]);
    let patch = Scene::diff(&old, &with_change);
    assert_eq!(patch.pages.len(), 1);
    match &patch.pages[0] {
        PagePatch::UpdatePage { index: 1, ops } => {
            assert_eq!(
                ops,
                &vec![OpPatch::Update {
                    index: 0,
                    op: text(0, 0, 66, 3),
                }]
            );
        }
        other => panic!("expected only page 1 update, got {other:?}"),
    }
    let mut applied = simple_scene(&[p0.clone(), p1.clone(), p2.clone()]);
    applied.apply_patch(&patch).expect("update middle page");
    assert_eq!(applied, with_change);

    let replacement = vec![
        text(1, 1, 1, 20),
        text(2, 2, 2, 21),
        text(3, 3, 3, 22),
        text(4, 4, 4, 23),
    ];
    let replaced = simple_scene(&[p0.clone(), replacement.clone(), p2.clone()]);
    let patch = Scene::diff(&old, &replaced);
    match &patch.pages[..] {
        [PagePatch::ReplacePage { index: 1, .. }] => {}
        other => panic!("expected ReplacePage for wholesale change, got {other:?}"),
    }
    let mut applied = simple_scene(&[p0, p1, p2]);
    applied.apply_patch(&patch).expect("replace page");
    assert_eq!(applied, replaced);
}

#[test]
fn font_table_prologue_and_code_space_changes_are_header_patches() {
    let pages = vec![vec![text(0, 0, 65, 1), rect(0, PT, PT, PT, 2)]];
    let old = build_scene(
        &["%%Old"],
        &[(font("cmr10", 10 * PT), CodeSpace::Tex)],
        &pages,
    );
    let new = build_scene(
        &["%%New", "/extra 1 def"],
        &[
            (font("cmr10", 10 * PT), CodeSpace::Tex),
            (font("cmti10", 10 * PT), CodeSpace::GlyphId),
        ],
        &pages,
    );
    assert_eq!(old.ops(), new.ops());
    let patch = Scene::diff(&old, &new);
    assert!(
        patch.pages.is_empty(),
        "unchanged page ops need no page patch"
    );
    let header = patch.header.as_ref().expect("header changed");
    assert_eq!(
        header.prologue,
        vec!["%%New".to_string(), "/extra 1 def".to_string()]
    );
    assert_eq!(header.fonts.len(), 2);
    assert_eq!(header.code_spaces, vec![CodeSpace::Tex, CodeSpace::GlyphId]);
    let bytes = patch.encode();
    assert_eq!(Patch::decode(&bytes), Ok(patch.clone()));
    let mut applied = build_scene(
        &["%%Old"],
        &[(font("cmr10", 10 * PT), CodeSpace::Tex)],
        &pages,
    );
    applied.apply_patch(&patch).expect("apply header patch");
    assert_eq!(applied, new);
    assert_eq!(applied.op_ids(), new.op_ids());
    assert_eq!(applied.digest(), new.digest());
    assert_ne!(old.digest(), new.digest());
    assert_ne!(old.header_digest(), new.header_digest());
    assert_eq!(old.page_digests()[0], old.page_digest(0).expect("page 0"));
    assert_ne!(old.page_digest(0), new.page_digest(0));
}

#[test]
fn gradient_tiling_mask_image_and_group_roundtrip_and_diff() {
    let page_old = vec![gradient_path(1), mask_op(10), image_op(30), clip_op(40)];
    let mut page_old = page_old;
    page_old.extend(group_ops(50));
    let old = simple_scene(&[page_old.clone()]);

    let page_new = vec![gradient_path(2), mask_op(10), image_op(30), clip_op(40)];
    let mut page_new = page_new;
    page_new.extend(group_ops(50));
    let new = simple_scene(&[page_new.clone()]);

    for op in &old.ops()[..old.ops().len() - 1] {
        let bytes = op.encode();
        assert_eq!(bytes, op.to_bytes());
        assert_eq!(Op::decode(&bytes), Ok(op.clone()));
        assert_eq!(Op::from_bytes(&bytes), Ok(op.clone()));
        assert_eq!(bytes, op.clone().encode(), "deterministic op bytes");
    }

    let patch = Scene::diff(&old, &new);
    assert_eq!(patch.pages.len(), 1);
    let bytes = patch.encode();
    assert_eq!(bytes, Scene::diff(&old, &new).encode());
    assert_eq!(Patch::decode(&bytes), Ok(patch.clone()));
    let decoded = Patch::decode(&bytes).expect("patch decodes");
    let mut applied = simple_scene(&[page_old]);
    decoded.apply(&mut applied).expect("apply rich patch");
    assert_eq!(applied, new);

    let mut replaced = page_new;
    replaced[1] = Op::Path {
        start: Point { x: 0, y: 0 },
        segments: vec![Segment::Move(Point { x: 0, y: 0 }), Segment::Close],
        paint: Paint::Eofill,
        colour: Colour::Gray(1),
        width: 0,
        dash: Vec::new(),
        join: 0,
        cap: 0,
        miter: 10.0,
        opacity: 1.0,
        shading: None,
        tiling: None,
        blend: None,
        mask: None,
        span: span(99),
    };
    let new2 = simple_scene(&[replaced]);
    let patch = Scene::diff(&new, &new2);
    let mut applied = simple_scene(&[new.ops()[..new.ops().len() - 1].to_vec()]);
    applied.apply_patch(&patch).expect("apply path change");
    assert_eq!(applied, new2);
}

#[test]
fn page_encoding_patch_variants_and_decode_errors() {
    let header = SceneHeader {
        prologue: vec!["a".to_string(), "line two".to_string()],
        fonts: vec![default_font()],
        code_spaces: vec![CodeSpace::GlyphId],
    };
    assert_eq!(SceneHeader::decode(&header.encode()), Ok(header.clone()));

    let page = PageContent::from_slice(&[rect(0, 0, 1, 1, 1), page_break(10, 20)]);
    assert_eq!(PageContent::decode(&page.encode()), Ok(page.clone()));
    assert_eq!(
        page.size(),
        Some(prelum_scene::PageSize {
            width: 10,
            height: 20
        })
    );

    let patch = Patch {
        header: Some(header),
        pages: vec![
            PagePatch::InsertPage {
                index: 0,
                page: page.clone(),
            },
            PagePatch::RemovePage { index: 1 },
            PagePatch::UpdatePage {
                index: 0,
                ops: vec![
                    OpPatch::Insert {
                        index: 0,
                        op: rect(1, 2, 3, 4, 5),
                    },
                    OpPatch::Update {
                        index: 1,
                        op: text(0, 0, 9, 10),
                    },
                    OpPatch::Remove { index: 2 },
                ],
            },
            PagePatch::ReplacePage {
                index: 2,
                page: page.clone(),
            },
        ],
    };
    let bytes = patch.encode();
    assert_eq!(bytes, patch.to_bytes());
    assert_eq!(Patch::decode(&bytes), Ok(patch.clone()));
    assert_eq!(Patch::from_bytes(&bytes), Ok(patch.clone()));
    assert_eq!(bytes.len(), patch.encode().len());

    let id = OpId::new(3, 4, &rect(0, 0, 1, 1, 7));
    let id_bytes = id.encode();
    assert_eq!(id_bytes.len(), 28);
    assert_eq!(OpId::decode(&id_bytes), Ok(id));
    assert_eq!(OpId::from_bytes(&id_bytes), Ok(id));

    assert_eq!(Patch::decode(b""), Err(DecodeError::UnexpectedEnd));
    assert_eq!(Patch::decode(b"NOPE"), Err(DecodeError::BadMagic));
    assert_eq!(
        Patch::decode(&[b'P', b'L', b'S', b'P', 99, 0]),
        Err(DecodeError::UnsupportedVersion(99))
    );
    let mut truncated = bytes.clone();
    truncated.pop();
    assert_eq!(Patch::decode(&truncated), Err(DecodeError::UnexpectedEnd));
    let mut trailing = bytes;
    trailing.push(0);
    assert_eq!(Patch::decode(&trailing), Err(DecodeError::TrailingBytes));

    assert_eq!(Op::decode(&[]), Err(DecodeError::UnexpectedEnd));
    assert_eq!(
        Op::decode(&[255]),
        Err(DecodeError::InvalidTag {
            kind: "op",
            tag: 255
        })
    );
    assert_eq!(Op::decode(&[0]), Err(DecodeError::UnexpectedEnd));
    let valid = rect(0, 0, 1, 1, 1).encode();
    let mut op_trailing = valid;
    op_trailing.push(0);
    assert_eq!(Op::decode(&op_trailing), Err(DecodeError::TrailingBytes));
    let mut id_trailing = id_bytes;
    id_trailing.push(0);
    assert_eq!(OpId::decode(&id_trailing), Err(DecodeError::TrailingBytes));

    let unknown_mime = Op::Image {
        origin: Point::default(),
        u: Point::default(),
        v: Point::default(),
        data: Arc::from(&b"x"[..]),
        mime: "image/unknown",
        interpolate: false,
        span: SourceSpan::SYNTHETIC,
    };
    assert_eq!(
        Op::decode(&unknown_mime.encode()),
        Err(DecodeError::UnsupportedMime("image/unknown".to_string()))
    );
}

#[test]
fn op_ids_and_digests_are_deterministic_and_content_sensitive() {
    let page0 = vec![rect(0, 0, PT, PT, 0), text(0, PT, 65, 3)];
    let page1 = vec![rect(0, 0, PT, PT, 0), text(0, PT, 65, 3)];
    let scene = simple_scene(&[page0.clone(), page1.clone()]);
    let same = simple_scene(&[page0.clone(), page1.clone()]);
    assert_eq!(scene.op_ids(), same.op_ids());
    assert_eq!(scene.op_ids().len(), 4);
    assert_eq!(scene.op_id(0, 0), Some(scene.op_ids()[0]));
    assert_eq!(scene.op_id(1, 1), Some(scene.op_ids()[3]));
    assert_eq!(scene.op_id(0, 2), None);
    assert_eq!(scene.op_id(1, 2), None);
    assert_eq!(scene.op_id(2, 0), None);
    let ids = scene.op_ids();
    assert_ne!(ids[0], ids[2], "page ordinal distinguishes identical ops");
    assert_ne!(ids[0], ids[1], "index/span distinguish ops on one page");
    let mut sorted = ids.clone();
    sorted.sort();
    let mut sorted_reverse = ids;
    sorted_reverse.sort_by(|a, b| b.cmp(a));
    sorted_reverse.reverse();
    assert_eq!(sorted, sorted_reverse);

    let different_span = simple_scene(&[vec![
        Op::Rect {
            x: 0,
            y: 0,
            width: PT,
            height: PT,
            colour: Colour::Gray(0),
            turn: None,
            opacity: 1.0,
            span: span(99),
        },
        text(0, PT, 65, 3),
    ]]);
    assert_ne!(scene.op_id(0, 0), different_span.op_id(0, 0));

    assert_eq!(scene.digest(), same.digest());
    assert_eq!(scene.digest().to_hex().len(), 64);
    assert_eq!(scene.page_digests()[0], scene.page_digests()[1]);
    assert_eq!(scene.page_digest(0), Some(scene.page_digests()[0]));
    assert_eq!(scene.page_digest(2), None);
    assert_ne!(scene.digest(), different_span.digest());
    assert_eq!(
        scene.page_digest(0),
        same.page_digest(0),
        "deterministic page digest"
    );
    assert_eq!(
        scene.header_digest(),
        same.header_digest(),
        "deterministic header digest"
    );

    let with_prologue = build_scene(
        &["prologue"],
        &[(default_font(), CodeSpace::Tex)],
        &[page0.clone(), page1.clone()],
    );
    assert_ne!(scene.digest(), with_prologue.digest());
    assert_ne!(scene.header_digest(), with_prologue.header_digest());
    assert_ne!(
        scene.page_digest(0),
        with_prologue.page_digest(0),
        "page cache key includes prologue"
    );
    let view_digest_a = {
        let rebuilt = simple_scene(&[page0.clone(), page1.clone()]);
        rebuilt.pages().next().expect("page").digest()
    };
    let view_digest_b = {
        let rebuilt = build_scene(
            &["other prologue"],
            &[(font("other", 12 * PT), CodeSpace::GlyphId)],
            &[page0, page1],
        );
        rebuilt.pages().next().expect("page").digest()
    };
    assert_eq!(view_digest_a, view_digest_b);

    let with_break_size = {
        let mut s = Scene::default();
        s.add_font(default_font());
        s.push(rect(0, 0, PT, PT, 0));
        s.push(text(0, PT, 65, 3));
        s.push(page_break(1, 2));
        s
    };
    let plain_break = {
        let mut s = Scene::default();
        s.add_font(default_font());
        s.push(rect(0, 0, PT, PT, 0));
        s.push(text(0, PT, 65, 3));
        s.push(page_break(40 * PT, 50 * PT));
        s
    };
    assert_ne!(with_break_size.digest(), plain_break.digest());
}

#[test]
fn apply_errors_are_atomic_and_variants_work() {
    let original = simple_scene(&[vec![rect(0, 0, PT, PT, 0)]]);
    let mut scene = simple_scene(&[vec![rect(0, 0, PT, PT, 0)]]);
    let bad_index = Patch {
        header: None,
        pages: vec![PagePatch::RemovePage { index: 99 }],
    };
    assert_eq!(
        bad_index.apply(&mut scene),
        Err(PatchError::PageIndexOutOfRange {
            index: 99,
            pages: 1
        })
    );
    assert_eq!(scene, original);

    let empty_page = Patch {
        header: None,
        pages: vec![PagePatch::InsertPage {
            index: 0,
            page: PageContent::default(),
        }],
    };
    assert_eq!(empty_page.apply(&mut scene), Err(PatchError::EmptyPage));
    assert_eq!(scene, original);

    let missing = Patch {
        header: None,
        pages: vec![PagePatch::UpdatePage {
            index: 0,
            ops: vec![OpPatch::Remove { index: 9 }],
        }],
    };
    assert_eq!(
        missing.apply(&mut scene),
        Err(PatchError::OpIndexOutOfRange {
            page: 0,
            index: 9,
            ops: 2
        })
    );
    assert_eq!(scene, original);

    let misplaced = PageContent {
        ops: vec![page_break(1, 1), rect(0, 0, 1, 1, 1)],
    };
    let bad_replace = Patch {
        header: None,
        pages: vec![PagePatch::ReplacePage {
            index: 0,
            page: misplaced,
        }],
    };
    assert_eq!(
        bad_replace.apply(&mut scene),
        Err(PatchError::MisplacedPageBreak)
    );
    assert_eq!(scene, original);

    let mismatched_header = SceneHeader {
        prologue: Vec::new(),
        fonts: vec![default_font()],
        code_spaces: Vec::new(),
    };
    let bad_header = Patch {
        header: Some(mismatched_header),
        pages: Vec::new(),
    };
    assert_eq!(
        bad_header.apply(&mut scene),
        Err(PatchError::CodeSpaceMismatch)
    );
    assert_eq!(scene, original);
}

#[test]
fn diff_apply_generated_round_trip() {
    #[derive(Clone)]
    struct PageDef {
        ops: Vec<Op>,
        end: Option<(i32, i32)>,
    }

    #[derive(Clone)]
    struct SceneDef {
        prologue: Vec<String>,
        fonts: Vec<(Font, CodeSpace)>,
        pages: Vec<PageDef>,
    }

    fn lcg(state: &mut u64) -> u32 {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (*state >> 32) as u32
    }

    fn random_op(state: &mut u64, mark: u32) -> Op {
        match lcg(state) % 7 {
            0 => rect(
                (lcg(state) % 200) as i32,
                (lcg(state) % 200) as i32,
                (lcg(state) % 100 + 1) as i32,
                (lcg(state) % 100 + 1) as i32,
                mark,
            ),
            1 => text(
                (lcg(state) % 100) as i32,
                (lcg(state) % 100) as i32,
                65 + lcg(state) % 26,
                mark,
            ),
            2 => image_op(mark),
            3 => mask_op(mark),
            4 => clip_op(mark),
            5 => gradient_path(mark),
            _ => {
                let mut group = group_ops(mark);
                group.remove(1)
            }
        }
    }

    fn build(def: &SceneDef) -> Scene {
        let mut scene = Scene::default();
        for text in &def.prologue {
            scene.prologue(text);
        }
        for (font, space) in &def.fonts {
            scene.add_font_in(font.clone(), *space);
        }
        for page in &def.pages {
            for op in &page.ops {
                scene.push(op.clone());
            }
            if let Some((width, height)) = page.end {
                scene.push(page_break(width, height));
            }
        }
        scene
    }

    let mut state = 0x1234_5678_9abc_def0u64;
    for round in 0..80u32 {
        let mut def = SceneDef {
            prologue: if lcg(&mut state) % 3 == 0 {
                vec!["prologue-a".to_string()]
            } else {
                Vec::new()
            },
            fonts: vec![(default_font(), CodeSpace::Tex)],
            pages: Vec::new(),
        };
        if lcg(&mut state) % 4 == 0 {
            def.fonts.push((
                font("cmti10", 8 * PT),
                if lcg(&mut state) % 2 == 0 {
                    CodeSpace::GlyphId
                } else {
                    CodeSpace::Tex
                },
            ));
        }
        let page_count = (lcg(&mut state) % 5) as usize;
        let mut mark = 1u32;
        for page_index in 0..page_count {
            let op_count = (lcg(&mut state) % 5) as usize;
            let mut ops = Vec::new();
            for _ in 0..op_count {
                ops.push(random_op(&mut state, mark));
                mark += 10;
            }
            let end = if page_index + 1 == page_count && lcg(&mut state) % 3 == 0 {
                None
            } else {
                Some((
                    10 * PT + (lcg(&mut state) % 10) as i32,
                    20 * PT + (lcg(&mut state) % 10) as i32,
                ))
            };
            def.pages.push(PageDef { ops, end });
        }

        let mut next = def.clone();
        let mutations = 1 + lcg(&mut state) % 4;
        for _ in 0..mutations {
            match lcg(&mut state) % 9 {
                0 if !next.pages.is_empty() => {
                    let at = (lcg(&mut state) as usize) % next.pages.len();
                    next.pages.remove(at);
                }
                1 if !next.pages.is_empty() => {
                    let at = (lcg(&mut state) as usize) % next.pages.len();
                    next.pages[at].ops.push(random_op(&mut state, mark));
                    mark += 10;
                }
                2 if !next.pages.is_empty() => {
                    let at = (lcg(&mut state) as usize) % next.pages.len();
                    if !next.pages[at].ops.is_empty() {
                        let op_at = (lcg(&mut state) as usize) % next.pages[at].ops.len();
                        next.pages[at].ops[op_at] = random_op(&mut state, mark);
                        mark += 10;
                    }
                }
                3 if !next.pages.is_empty() => {
                    let at = (lcg(&mut state) as usize) % next.pages.len();
                    if next.pages[at].ops.len() > 1 {
                        let op_at = (lcg(&mut state) as usize) % next.pages[at].ops.len();
                        next.pages[at].ops.remove(op_at);
                    }
                }
                4 => {
                    let at = (lcg(&mut state) as usize) % (next.pages.len() + 1);
                    next.pages.insert(
                        at,
                        PageDef {
                            ops: vec![random_op(&mut state, mark)],
                            end: Some((30 * PT, 40 * PT)),
                        },
                    );
                    mark += 10;
                }
                5 if !next.pages.is_empty() => {
                    let at = (lcg(&mut state) as usize) % next.pages.len();
                    next.pages[at].end = match next.pages[at].end {
                        Some((w, h)) => Some((w + 1, h)),
                        None => Some((25 * PT, 35 * PT)),
                    };
                }
                6 => {
                    if next.prologue.is_empty() {
                        next.prologue.push("generated".to_string());
                    } else {
                        next.prologue.clear();
                    }
                }
                7 => {
                    if next.fonts.len() == 1 {
                        next.fonts
                            .push((font("generated", 9 * PT), CodeSpace::GlyphId));
                    } else {
                        next.fonts[1].0.shift += 1;
                    }
                }
                _ if !next.pages.is_empty() => {
                    let at = (lcg(&mut state) as usize) % next.pages.len();
                    next.pages[at].ops.extend(group_ops(mark));
                    mark += 10;
                }
                _ => {
                    next.pages.push(PageDef {
                        ops: vec![],
                        end: Some((10 * PT, 10 * PT)),
                    });
                }
            }
        }

        let old_def = def.clone();
        let old = build(&def);
        let new = build(&next);
        let patch = Scene::diff(&old, &new);
        assert_eq!(
            patch.is_empty(),
            old == new,
            "round {round}: empty patch iff scenes equal"
        );
        let bytes = patch.encode();
        assert_eq!(
            bytes,
            Scene::diff(&old, &new).encode(),
            "round {round}: deterministic patch bytes"
        );
        let decoded = Patch::decode(&bytes).expect("decoded patch");
        assert_eq!(decoded, patch, "round {round}: patch round trip");
        let mut applied = build(&old_def);
        decoded
            .apply(&mut applied)
            .expect("generated patch applies");
        assert_eq!(applied, new, "round {round}: apply reconstructs new scene");
        assert_eq!(applied.digest(), new.digest(), "round {round}: digest");
        assert_eq!(applied.op_ids(), new.op_ids(), "round {round}: op ids");
        assert_eq!(
            applied.page_digests(),
            new.page_digests(),
            "round {round}: page digests"
        );
    }
}

#[test]
fn page_memo_reuses_unchanged_pages_and_computes_when_disabled() {
    let mut scene = Scene::default();
    scene.add_font(default_font());
    scene.push(rect(0, 0, 10 * PT, 10 * PT, 1));
    scene.push(page_break(20 * PT, 20 * PT));
    let mut memo = PageMemo::new(4);
    let mut writes = 0usize;
    let first = memo
        .get_for_page(&scene, 0, || {
            writes += 1;
            b"page".to_vec()
        })
        .expect("page 0 exists");
    let second = memo
        .get_for_page(&scene, 0, || {
            writes += 1;
            b"other".to_vec()
        })
        .expect("page 0 exists");
    assert_eq!(writes, 1);
    assert!(Rc::ptr_eq(&first, &second));
    assert_eq!(memo.get_for_page(&scene, 1, || b"none".to_vec()), None);
    assert_eq!(memo.stats().hits, 1);
    assert_eq!(memo.stats().misses, 1);

    let mut edited = Scene::default();
    edited.add_font(default_font());
    edited.push(rect(0, 0, 12 * PT, 10 * PT, 2));
    edited.push(page_break(20 * PT, 20 * PT));
    memo.get_for_page(&edited, 0, || {
        writes += 1;
        b"edited".to_vec()
    })
    .expect("edited page 0 exists");
    assert_eq!(writes, 2, "an edited page misses");

    let mut off = PageMemo::new(0);
    let mut off_writes = 0usize;
    let value = off
        .get_for_page(&scene, 0, || {
            off_writes += 1;
            7u8
        })
        .expect("page 0 exists");
    assert_eq!((*value, off_writes), (7, 1));
}
