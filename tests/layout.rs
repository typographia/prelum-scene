//! PERF-01/PERF-08 layout guards and deterministic golden baselines.
//!
//! Boxing large optional op payloads must shrink `Op` without changing the
//! canonical codec, patch, identity or digest bytes.

use prelum_input::{SourceId, SourceSpan};
use prelum_scene::{
    Colour, Digest, Font, FontId, MaskShape, Op, OpPatch, PageContent, Paint, PlacedGlyph, Point,
    Patch, Scene, Segment, Shading, TileShape, Tiling,
};

const PT: i32 = 65_536;

fn span(mark: u32) -> SourceSpan {
    SourceSpan::new(SourceId(1), mark, mark + 3)
}

fn hex(digest: Digest) -> String {
    digest.to_hex()
}

#[test]
fn scene_op_layout_stays_compact() {
    // PERF-01/PERF-08 layout guard: `Op` is moved and cloned through the
    // scene, writers and patch code.  Before boxing `Op::Path`'s shading and
    // tiling it was 344 bytes; the boxed layout is 152.
    let op = core::mem::size_of::<Op>();
    assert!(op <= 152, "Op grew to {op} bytes");
    assert!(
        core::mem::size_of::<MaskShape>() <= 64,
        "MaskShape grew to {} bytes",
        core::mem::size_of::<MaskShape>()
    );
    assert!(
        core::mem::size_of::<Shading>() <= 56,
        "Shading grew to {} bytes",
        core::mem::size_of::<Shading>()
    );
    assert!(core::mem::size_of::<TileShape>() <= 64);
    assert!(core::mem::size_of::<Segment>() <= 28);
    assert_eq!(core::mem::size_of::<Point>(), 8);
    assert_eq!(core::mem::size_of::<Option<Box<Shading>>>(), 8);
    assert_eq!(core::mem::size_of::<Option<Box<Tiling>>>(), 8);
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
        ops: vec![rect(1, 2, 3, 4, mark + 1)],
        matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        span: span(mark),
    }
}

fn turned_rect(mark: u32) -> Op {
    Op::Rect {
        x: 1,
        y: 2,
        width: 3,
        height: 4,
        colour: Colour::Gray(9),
        turn: Some(Box::new([1.0, 0.0, 0.0, 1.0, 10.0, 20.0])),
        opacity: 0.75,
        span: span(mark),
    }
}

fn text_op(mark: u32) -> Op {
    Op::Text {
        x: 1,
        y: 2,
        font: FontId(0),
        width: 3,
        glyphs: vec![PlacedGlyph {
            code: 65,
            advance: 3,
            x_offset: 1,
            y_offset: 2,
        }],
        text: Some(vec![65]),
        matrix: Some(Box::new([0.5, 0.5, -0.5, 0.5, 4.0, 5.0])),
        colour: Colour::Gray(0),
        opacity: 1.0,
        span: span(mark),
    }
}

fn build(ops: Vec<Op>) -> Scene {
    let mut scene = Scene::default();
    scene.add_font(Font {
        name: b"cmr10".to_vec().into_boxed_slice(),
        size: 10 * PT,
        shift: 0,
    });
    for op in ops {
        scene.push(op);
    }
    scene.push(Op::PageBreak {
        width: 40 * PT,
        height: 50 * PT,
        span: SourceSpan::SYNTHETIC,
    });
    scene
}

#[test]
fn boxed_op_codec_patch_and_digest_golden_unchanged() {
    // These bytes were produced by the pre-boxing representation.  Boxing is
    // a memory-layout change only: the canonical encoding, fingerprints,
    // scene/page digests and patch bytes must be byte-for-byte identical.
    for (name, op, len, digest, fingerprint) in [
        (
            "gradient_path",
            gradient_path(1),
            331,
            "558f0162f0c868a56fca2ea43b32d9dcd4a29ef583195462d037c79a923c1742",
            11_466_519_392_163_854_469,
        ),
        (
            "mask_op",
            mask_op(10),
            293,
            "37ab9ab08d28c1d34c0418f33c6de497966207801f5e611c264b8a00b558227d",
            15_809_940_405_650_648_712,
        ),
        (
            "turned_rect",
            turned_rect(20),
            88,
            "124c76b9ec817800e26fc185ec16c0e30089f97a9073d4300c09881f3bf2654a",
            16_572_017_762_992_137_240,
        ),
        (
            "text_op",
            text_op(30),
            123,
            "8dc4a151fee8543303aa1d38e430451659562d1aa013491e3b7e6ba1e031a340",
            2_096_719_211_030_948_855,
        ),
    ] {
        let bytes = op.encode();
        assert_eq!(bytes.len(), len, "{name}: encoded length");
        assert_eq!(hex(Digest::of(&bytes)), digest, "{name}: encoded digest");
        assert_eq!(op.fingerprint(), fingerprint, "{name}: fingerprint");
        assert_eq!(bytes, op.to_bytes(), "{name}: deterministic encoding");
        assert_eq!(Op::decode(&bytes), Ok(op.clone()), "{name}: decode");
        assert_eq!(Op::from_bytes(&bytes), Ok(op.clone()), "{name}: from_bytes");
        assert_eq!(op.clone().encode(), bytes, "{name}: round trip bytes");
    }

    let gradient = gradient_path(1);
    assert!(gradient.shading().is_some());
    assert!(gradient.tiling().is_some());
    assert!(text_op(30).text_matrix().is_some());
    assert!(mask_op(10).shading().is_none());
    let Op::Mask { shapes, .. } = mask_op(10) else {
        unreachable!();
    };
    assert!(shapes[0].shading().is_some());

    let old_ops = vec![gradient_path(1), mask_op(10), turned_rect(20), text_op(30)];
    let new_ops = vec![gradient_path(2), mask_op(10), turned_rect(20), text_op(30)];
    let old = build(old_ops.clone());
    let new = build(new_ops);
    assert_eq!(
        hex(old.digest()),
        "ecd9585c6bf6414e17692ca681671b7978a1e71ba23089fd3a8066bfff234018"
    );
    assert_eq!(
        hex(old.page_digest(0).expect("page 0")),
        "80670ea5e15b80728a1d7bfa9f460406ebacb27eb3411668402a6403f92d2843"
    );
    let page_bytes = PageContent::from_slice(old.ops()).encode();
    assert_eq!(page_bytes.len(), 864);
    assert_eq!(
        hex(Digest::of(&page_bytes)),
        "3e02d06844604d0974a173f4f7ed31ba97945ef4ecf45ea60ee6d31d9c9fdd77"
    );
    assert_eq!(
        PageContent::decode(&page_bytes),
        Ok(PageContent::from_slice(old.ops()))
    );

    let patch = Scene::diff(&old, &new);
    assert!(matches!(
        patch.pages.as_slice(),
        [prelum_scene::PagePatch::UpdatePage { index: 0, ops }]
            if matches!(ops.as_slice(), [OpPatch::Update { index: 0, .. }])
    ));
    assert_eq!(patch, Scene::diff(&old, &new), "deterministic diff");
    let patch_bytes = patch.encode();
    assert_eq!(patch_bytes.len(), 363);
    assert_eq!(
        hex(Digest::of(&patch_bytes)),
        "d0a0a5777feef56624c724ea8933c3661df65cde00083c61031661528cb7595c"
    );
    assert_eq!(patch_bytes, patch.to_bytes());
    let decoded = Patch::decode(&patch_bytes).expect("patch decodes");
    assert_eq!(decoded, patch);
    assert_eq!(Patch::from_bytes(&patch_bytes), Ok(patch));
    let mut applied = build(old_ops);
    decoded.apply(&mut applied).expect("golden patch applies");
    assert_eq!(applied, new);
    assert_eq!(applied.digest(), new.digest());
    assert_eq!(applied.op_ids(), new.op_ids());
    assert_eq!(applied.page_digests(), new.page_digests());
}

#[test]
fn scene_and_patch_encoding_is_repeatable() {
    let old_ops = vec![
        gradient_path(1),
        mask_op(10),
        turned_rect(20),
        text_op(30),
    ];
    let old = build(old_ops.clone());
    let old_again = build(old_ops);
    let new = build(vec![
        gradient_path(2),
        mask_op(10),
        turned_rect(20),
        text_op(30),
    ]);

    let page_bytes = PageContent::from_slice(old.ops()).encode();
    assert_eq!(
        PageContent::from_slice(old_again.ops()).encode(),
        page_bytes,
        "page encoding is deterministic"
    );
    assert_eq!(
        PageContent::decode(&page_bytes)
            .expect("page decodes")
            .encode(),
        page_bytes,
        "page round trip bytes are stable"
    );
    assert_eq!(
        PageContent::from_slice(old.ops()).digest(),
        PageContent::from_slice(old_again.ops()).digest(),
        "page digest is deterministic"
    );
    assert_eq!(old.digest(), old_again.digest(), "scene digest");
    assert_eq!(old.header_digest(), old_again.header_digest(), "header digest");
    assert_eq!(old.page_digest(0), old_again.page_digest(0), "page digest");

    let patch = Scene::diff(&old, &new);
    let patch_bytes = patch.encode();
    assert_eq!(
        Scene::diff(&old_again, &new).encode(),
        patch_bytes,
        "patch encoding is deterministic"
    );
    assert_eq!(
        patch.to_bytes(),
        patch_bytes,
        "patch to_bytes repeats encode"
    );
    assert_eq!(
        Patch::decode(&patch_bytes)
            .expect("patch decodes")
            .encode(),
        patch_bytes,
        "patch round trip bytes are stable"
    );
}

