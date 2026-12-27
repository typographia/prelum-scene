//! The walk from a page box to a scene.
//!
//! Every test builds the box list by hand, so the expected geometry is the
//! arithmetic in the test, not a number copied from a run.

use prelum_box::{Dimensions, Glue, Glyph, HList, Node, Target, VList};
use prelum_input::SourceSpan;
use prelum_scene::{Font, Op, Scene};

/// One point, in scaled points.
const PT: i32 = 65_536;

/// Scaled points per big point, the unit of an `Op` matrix.
const SP_PER_BP: f64 = 65_536.0 * 7227.0 / 7200.0;

fn bp(sp: i32) -> f64 {
    f64::from(sp) / SP_PER_BP
}

fn glyph(font: u16, ch: u32, width: i32) -> Node {
    Node::Glyph(Glyph::new(font, ch, Dimensions::new(width, 0, 0)))
}

fn glyph_with_height(font: u16, ch: u32, width: i32, height: i32) -> Node {
    Node::Glyph(Glyph::new(font, ch, Dimensions::new(width, height, 0)))
}

fn hbox(list: Vec<Node>) -> Node {
    Node::HList(HList::packed(list, Target::Natural))
}

fn page(list: Vec<Node>) -> VList {
    VList::packed(list, Target::Natural, 0)
}

fn fonts() -> Vec<Font> {
    vec![
        Font {
            name: b"cmr10".to_vec().into_boxed_slice(),
            size: 10 * PT,
            shift: 0,
        },
        Font {
            name: b"cmti10".to_vec().into_boxed_slice(),
            size: 10 * PT,
            shift: 0,
        },
    ]
}

/// The text ops, in order.
fn texts(scene: &Scene) -> Vec<&Op> {
    scene
        .ops()
        .iter()
        .filter(|op| matches!(op, Op::Text { .. }))
        .collect()
}

#[test]
fn rule_success_a_special_takes_its_parameters_out_of_the_program() {
    // dvips reads `llx=`, `hscale=` and friends out of the special's text and
    // hands them to the prologue, so they never reach the program.  A body
    // with a parameter is not the same drawing as one without.
    let plain = page(vec![hbox(vec![Node::special(
        b"ps: @beginspecial 4 pgfw 0 0 moveto 10 0 lineto stroke".to_vec(),
    )])]);
    let scaled = page(vec![hbox(vec![Node::special(
        b"ps: hscale=2 vscale=2 @beginspecial 4 pgfw 0 0 moveto 10 0 lineto stroke".to_vec(),
    )])]);
    let bare = Scene::from_page(&plain, &fonts());
    let wide = Scene::from_page(&scaled, &fonts());
    let width = |scene: &Scene| {
        scene
            .ops()
            .iter()
            .find_map(|op| match op {
                Op::Path { width, .. } => Some(*width),
                _ => None,
            })
            .expect("a path")
    };
    assert_eq!(width(&wide), 2 * width(&bare), "the frame's scale doubles the pen");
}

#[test]
fn rule_success_a_name_defined_on_one_page_is_defined_on_the_next() {
    // dvips runs one PostScript program for the whole job, so a definition
    // a page makes outlives it.  The graphics state does not: a page that
    // translated without restoring must not move the next page's drawing.
    let first = page(vec![hbox(vec![Node::special(
        b"ps: /w 12 def 100 100 translate".to_vec(),
    )])]);
    let second = page(vec![hbox(vec![Node::special(
        b"ps: 0 0 moveto 10 0 lineto w setlinewidth stroke".to_vec(),
    )])]);
    let mut scene = Scene::default();
    scene.push_page(&first, &fonts());
    scene.push_page(&second, &fonts());
    let paths: Vec<(i32, i32)> = scene
        .ops()
        .iter()
        .filter_map(|op| match op {
            Op::Path { width, start, .. } => Some((*width, start.x)),
            _ => None,
        })
        .collect();
    // The same two specials on one page are the reference for the width.
    let together = page(vec![
        hbox(vec![Node::special(b"ps: /w 12 def".to_vec())]),
        hbox(vec![Node::special(
            b"ps: 0 0 moveto 10 0 lineto w setlinewidth stroke".to_vec(),
        )]),
    ]);
    let same_page = Scene::from_page(&together, &fonts());
    let Op::Path { width, .. } = same_page
        .ops()
        .iter()
        .find(|op| matches!(op, Op::Path { .. }))
        .expect("a path")
    else {
        unreachable!()
    };
    assert_eq!(paths.len(), 1);
    assert_eq!(paths[0].0, *width, "the width is the first page's");
    assert_eq!(paths[0].1, 0, "the second page is not translated");
}

#[test]
fn rule_success_the_scene_follows_the_list_order() {
    // A page of three nodes: a line, a rule, a line.  The rule is between the
    // lines in the list, so it is between them in the scene.
    let body = page(vec![
        hbox(vec![glyph(0, u32::from(b'a'), 10)]),
        Node::rule(20, PT, 0),
        hbox(vec![glyph(0, u32::from(b'b'), 10)]),
    ]);
    let scene = Scene::from_page(&body, &fonts());
    let kinds: Vec<&str> = scene
        .ops()
        .iter()
        .map(|op| match op {
            Op::Text { .. } => "text",
            Op::Rect { .. } => "rect",
            Op::Path { .. } => "path",
            Op::Clip { .. } => "clip",
            Op::Unclip { .. } => "unclip",
            Op::Mask { .. } => "mask",
            Op::Group { .. } => "group",
            Op::EndGroup { .. } => "end-group",
            Op::PageBreak { .. } => "break",
            Op::Image { .. } => "image",
        })
        .collect();
    assert_eq!(kinds, ["text", "rect", "text", "break"]);
}

#[test]
fn rule_success_a_shape_keeps_its_kind() {
    // A 10pt by 1pt rule on the baseline of a line.  Its ink runs from one
    // point above the baseline to the baseline itself.
    let body = page(vec![hbox(vec![Node::rule(10 * PT, PT, 0)])]);
    let scene = Scene::from_page(&body, &fonts());
    match &scene.ops()[0] {
        Op::Rect {
            x,
            y,
            width,
            height,
            ..
        } => {
            assert_eq!(*x, 0);
            assert_eq!(*y, 0);
            assert_eq!(*width, 10 * PT);
            assert_eq!(*height, PT);
        }
        other => panic!("expected a rect, got {other:?}"),
    }
}

#[test]
fn rule_success_text_carries_resolved_metrics() {
    let body = page(vec![hbox(vec![
        glyph(0, u32::from(b'a'), 100),
        glyph(0, u32::from(b'b'), 200),
    ])]);
    let scene = Scene::from_page(&body, &fonts());
    match texts(&scene)[0] {
        Op::Text { width, glyphs, .. } => {
            assert_eq!(*width, 300);
            assert_eq!(glyphs[0].advance, 100);
            assert_eq!(glyphs[1].advance, 200);
        }
        other => panic!("expected text, got {other:?}"),
    }
}

#[test]
fn rule_success_a_glue_moves_the_cursor() {
    // Glyph, glue, glyph: two runs, the second one 150sp to the right, and no
    // op for the glue.
    let body = page(vec![hbox(vec![
        glyph(0, u32::from(b'a'), 50),
        Node::glue(Glue::new(100, 0, 0)),
        glyph(0, u32::from(b'b'), 50),
    ])]);
    let scene = Scene::from_page(&body, &fonts());
    assert_eq!(texts(&scene).len(), 2);
    match texts(&scene)[1] {
        Op::Text { x, .. } => assert_eq!(*x, 150),
        other => panic!("expected text, got {other:?}"),
    }
}

#[test]
fn rule_success_a_kern_moves_the_cursor() {
    // A kern is a gap, so it ends the run and moves the cursor by its width.
    let body = page(vec![hbox(vec![
        glyph(0, u32::from(b'A'), 50),
        Node::Kern(30),
        glyph(0, u32::from(b'V'), 50),
    ])]);
    let scene = Scene::from_page(&body, &fonts());
    assert_eq!(texts(&scene).len(), 2);
    match texts(&scene)[1] {
        Op::Text { x, .. } => assert_eq!(*x, 80),
        other => panic!("expected text, got {other:?}"),
    }
}

#[test]
fn rule_success_a_run_is_consecutive_glyphs_of_one_font() {
    let body = page(vec![hbox(vec![
        glyph(0, u32::from(b'a'), 10),
        glyph(0, u32::from(b'b'), 10),
        glyph(0, u32::from(b'c'), 10),
        glyph(1, u32::from(b'd'), 10),
    ])]);
    let scene = Scene::from_page(&body, &fonts());
    assert_eq!(texts(&scene).len(), 2);
    match texts(&scene)[0] {
        Op::Text { glyphs, .. } => assert_eq!(glyphs.len(), 3),
        other => panic!("expected text, got {other:?}"),
    }
}

#[test]
fn rule_success_the_page_starts_at_its_top_left() {
    // A line 70sp tall: its baseline is 70sp below the top of the page, and
    // the page is as tall as the line.
    let body = page(vec![hbox(vec![glyph_with_height(
        0,
        u32::from(b'a'),
        10,
        70,
    )])]);
    let scene = Scene::from_page(&body, &fonts());
    match texts(&scene)[0] {
        Op::Text { y, .. } => assert_eq!(*y, 70),
        other => panic!("expected text, got {other:?}"),
    }
    match &scene.ops()[1] {
        Op::PageBreak { height, .. } => assert_eq!(*height, 70),
        other => panic!("expected a break, got {other:?}"),
    }
}

#[test]
fn rule_success_a_font_is_entered_on_first_use() {
    // The italic font is used first, so it is entry zero, and the roman font
    // that appears twice is entered once.
    let body = page(vec![hbox(vec![
        glyph(1, u32::from(b'a'), 10),
        glyph(0, u32::from(b'b'), 10),
        glyph(1, u32::from(b'c'), 10),
        glyph(0, u32::from(b'd'), 10),
    ])]);
    let scene = Scene::from_page(&body, &fonts());
    assert_eq!(scene.fonts().len(), 2);
    assert_eq!(&*scene.fonts()[0].name, b"cmti10");
    assert_eq!(&*scene.fonts()[1].name, b"cmr10");
    assert_eq!(texts(&scene).len(), 4);
}

#[test]
fn rule_success_every_op_carries_its_span() {
    let body = page(vec![hbox(vec![glyph(0, u32::from(b'a'), 10)])]);
    let scene = Scene::from_page(&body, &fonts());
    for op in scene.ops() {
        assert_eq!(op.span(), SourceSpan::SYNTHETIC);
    }
    // And an op pushed by hand keeps the span it was given, so the provenance
    // slice changes no consumer.
    let span = SourceSpan::new(prelum_input::SourceId(3), 10, 20);
    let mut hand = Scene::default();
    hand.push(Op::Rect {
        x: 0,
        y: 0,
        width: 1,
        height: 1,
        colour: prelum_scene::Colour::Gray(0),
        turn: None,
        opacity: 1.0,
        span,
    });
    assert_eq!(hand.ops()[0].span(), span);
}

// ----------------------------------------------------------------
// APsSpecialDrawsAPath
// ----------------------------------------------------------------

#[test]
fn rule_success_a_ps_special_draws_a_path() {
    // pgf's ink is PostScript, not boxes: the walk hands each `ps:` special
    // to micro-gs, which turns `moveto`/`lineto`/`stroke` into a path at the
    // page point the special sits at.
    let body = page(vec![hbox(vec![
        glyph(0, u32::from(b'a'), 10),
        Node::special(b"color push rgb 1 0 0".to_vec()),
        Node::special(b"ps: pgfo".to_vec()),
        Node::special(b"ps: 0 0 moveto 10 0 lineto stroke".to_vec()),
        Node::special(b"color pop".to_vec()),
    ])]);
    // A picture's frame: dwindle `pgfo`/`pgfc` to what `@beginspecial` and
    // `@endspecial` do -- put the current point at the DVI cursor and turn
    // y around -- so the test does not need the dvips prologue.
    let mut scene = Scene::default();
    scene.prologue("/pgfo{gsave 1 -1 scale currentpoint translate newpath}def");
    scene.push_page(&body, &fonts());
    let paths: Vec<&Op> = scene
        .ops()
        .iter()
        .filter(|op| matches!(op, Op::Path { .. }))
        .collect();
    assert_eq!(paths.len(), 1, "{:?}", scene.ops());
    let Op::Path {
        start,
        paint,
        colour,
        ..
    } = paths[0]
    else {
        unreachable!("filtered");
    };
    // The glyph is 10 scaled points wide, so `pgfo` puts the picture's
    // origin 10 scaled points right of the box.
    assert_eq!(start.x, 10);
    assert_eq!(*paint, prelum_scene::Paint::Stroke);
    assert_eq!(*colour, prelum_scene::Colour::Rgb(255, 0, 0));
}

#[test]
fn rule_success_a_rotatebox_places_its_rule_about_the_cursor() {
    // graphicx's rotatebox uses a raw `ps:` special (no `@beginspecial`)
    // that turns page space about the DVI cursor, with the rule shipped
    // between it and its closing `grestore`.  A 4pt by 2pt rule at (30pt,
    // 8pt) on a 10pt baseline turns into x=28..30pt, y=6..10pt.
    let body = page(vec![hbox(vec![
        glyph_with_height(0, u32::from(b'a'), 0, 10 * PT),
        Node::Kern(30 * PT),
        Node::special(
            b"ps: gsave currentpoint currentpoint translate 90 neg rotate \
              neg exch neg exch translate"
                .to_vec(),
        ),
        Node::rule(4 * PT, 2 * PT, 0),
        Node::special(b"ps: currentpoint grestore moveto".to_vec()),
    ])]);
    let scene = Scene::from_page(&body, &fonts());
    let (width, height, turn) = scene
        .ops()
        .iter()
        .find_map(|op| match op {
            Op::Rect {
                width,
                height,
                turn: Some(turn),
                ..
            } => Some((*width, *height, &**turn)),
            _ => None,
        })
        .expect("a turned rule");
    assert_eq!((width, height), (4 * PT, 2 * PT));
    let corner = |x: f64, y: f64| {
        (
            turn[0] * x + turn[2] * y + turn[4],
            turn[1] * x + turn[3] * y + turn[5],
        )
    };
    let corners = [
        corner(0.0, 0.0),
        corner(bp(width), 0.0),
        corner(0.0, bp(height)),
        corner(bp(width), bp(height)),
    ];
    let min_x = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let max_x = corners
        .iter()
        .map(|p| p.0)
        .fold(f64::NEG_INFINITY, f64::max);
    let min_y = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
    let max_y = corners
        .iter()
        .map(|p| p.1)
        .fold(f64::NEG_INFINITY, f64::max);
    assert!((min_x - bp(28 * PT)).abs() < 1e-3, "min x {min_x}");
    assert!((max_x - bp(30 * PT)).abs() < 1e-3, "max x {max_x}");
    assert!((min_y - bp(6 * PT)).abs() < 1e-3, "min y {min_y}");
    assert!((max_y - bp(10 * PT)).abs() < 1e-3, "max y {max_y}");
}

#[test]
fn rule_success_a_rotatebox_turns_its_text_about_the_cursor() {
    // The same raw `ps:` rotation turns TeX's glyphs: the glyph's DVI point
    // is in page coordinates and its matrix must fix the cursor rather than
    // shifting it by the picture-anchor flip.
    let body = page(vec![hbox(vec![
        glyph_with_height(0, u32::from(b'a'), 0, 10 * PT),
        Node::Kern(30 * PT),
        Node::special(
            b"ps: gsave currentpoint currentpoint translate 90 neg rotate \
              neg exch neg exch translate"
                .to_vec(),
        ),
        glyph(0, u32::from(b'x'), 5 * PT),
        Node::special(b"ps: currentpoint grestore moveto".to_vec()),
    ])]);
    let scene = Scene::from_page(&body, &fonts());
    let (x, y, matrix) = scene
        .ops()
        .iter()
        .find_map(|op| match op {
            Op::Text {
                x,
                y,
                matrix: Some(matrix),
                ..
            } => Some((*x, *y, &**matrix)),
            _ => None,
        })
        .expect("a turned glyph");
    assert_eq!((x, y), (30 * PT, 10 * PT));
    let (local_x, local_y) = (bp(x), bp(y));
    let mapped = (
        matrix[0] * local_x + matrix[2] * local_y + matrix[4],
        matrix[1] * local_x + matrix[3] * local_y + matrix[5],
    );
    assert!((mapped.0 - bp(30 * PT)).abs() < 1e-3, "{mapped:?}");
    assert!((mapped.1 - bp(10 * PT)).abs() < 1e-3, "{mapped:?}");
    assert!(matrix[0].abs() < 1e-6 && (matrix[1] + 1.0).abs() < 1e-6);
    assert!((matrix[2] - 1.0).abs() < 1e-6 && matrix[3].abs() < 1e-6);
}

#[test]
fn rule_success_a_pdf_special_draws_a_path() {
    // Under `xetex` pgf draws through dvipdfmx specials: a `pdf:bcontent`,
    // one `pdf:code` per PDF operator, a `pdf:econtent`.  PDF's path and
    // colour operators are PostScript's with shorter names, so the walk
    // renames them and feeds the text to micro-gs, which is what turns
    // `m`/`l`/`S` into a path.
    let body = page(vec![hbox(vec![
        glyph(0, u32::from(b'a'), 10),
        Node::special(b"pdf:bcontent".to_vec()),
        Node::special(b"pdf:code q".to_vec()),
        Node::special(b"pdf:code 1 0 0 RG".to_vec()),
        Node::special(b"pdf:code 0.39851 w".to_vec()),
        Node::special(b"pdf:code 0 0 m".to_vec()),
        Node::special(b"pdf:code 28.34645 0 l".to_vec()),
        Node::special(b"pdf:code 28.34645 28.34645 l".to_vec()),
        Node::special(b"pdf:code S".to_vec()),
        Node::special(b"pdf:code Q".to_vec()),
        Node::special(b"pdf:econtent".to_vec()),
    ])]);
    let mut scene = Scene::default();
    scene.push_page(&body, &fonts());
    let paths: Vec<&Op> = scene
        .ops()
        .iter()
        .filter(|op| matches!(op, Op::Path { .. }))
        .collect();
    assert_eq!(paths.len(), 1, "{:?}", scene.ops());
    let Op::Path {
        segments,
        paint,
        colour,
        width,
        ..
    } = paths[0]
    else {
        unreachable!("filtered");
    };
    assert_eq!(segments.len(), 2, "two line segments");
    assert_eq!(*paint, prelum_scene::Paint::Stroke);
    assert_eq!(*colour, prelum_scene::Colour::Rgb(255, 0, 0));
    assert_eq!(*width, 26_215, "0.39851bp in scaled points");
}

#[test]
fn rule_failure_a_ps_special_draws_a_path_1() {
    // A special that is not a program -- a `header=` or a `color` -- draws
    // nothing.
    let body = page(vec![hbox(vec![
        Node::special(b"header=foo.pro".to_vec()),
        Node::special(b"ps: 0 0 moveto 10 0 lineto".to_vec()),
    ])]);
    let scene = Scene::from_page(&body, &fonts());
    assert!(
        !scene.ops().iter().any(|op| matches!(op, Op::Path { .. })),
        "{:?}",
        scene.ops()
    );
}

// ----------------------------------------------------------------
// ThePageSitsOnItsPaper
// ----------------------------------------------------------------

#[test]
fn rule_success_the_page_sits_on_its_paper() {
    // A document declares its sheet with `\special{papersize=}`; the box is
    // placed one inch in from the paper's corner, and the break that ends the
    // page carries the sheet, not the box.
    let body = page(vec![
        Node::special(b"papersize=614.295pt,794.96999pt".to_vec()),
        hbox(vec![glyph(0, u32::from(b'a'), 10)]),
    ]);
    let paper = prelum_scene::Paper {
        width: 0,
        height: 0,
        x: 7 * PT,
        y: 3 * PT,
    };
    let scene = Scene::from_page_on(&body, &fonts(), paper);
    let Op::Text { x, y, .. } = texts(&scene)[0] else {
        unreachable!("filtered");
    };
    assert_eq!((*x, *y), (7 * PT, 3 * PT));
    match scene.ops().last() {
        Some(Op::PageBreak { width, height, .. }) => {
            // 614.295 pt is 40,258,437 sp exactly: the fraction is 295/1000
            // of 65536, which is 19,333.12, and a digit at a time would
            // lose the remainder and land seven scaled points low.
            assert_eq!(*width, 40_258_437, "the declared width");
            assert_eq!(*height, 52_099_153, "the declared height");
        }
        other => panic!("the page does not end with a break: {other:?}"),
    }
}

#[test]
fn rule_failure_the_page_sits_on_its_paper_1() {
    // Without a `papersize` the sheet is the box, at the origin.
    let body = page(vec![hbox(vec![glyph(0, u32::from(b'a'), 10)])]);
    let scene = Scene::from_page(&body, &fonts());
    let Op::Text { x, y, .. } = texts(&scene)[0] else {
        unreachable!("filtered");
    };
    assert_eq!((*x, *y), (0, 0));
    let Op::PageBreak { width, height, .. } = scene.ops().last().unwrap() else {
        panic!("the page does not end with a break");
    };
    assert_eq!(*width, body.dims.width);
    assert_eq!(*height, body.dims.height + body.dims.depth);
}

#[test]
fn a_tag_lowers_to_nothing() {
    let plain = page(vec![hbox(vec![
        glyph(0, u32::from(b'a'), 10),
        glyph(0, u32::from(b'b'), 10),
    ])]);
    let tagged = page(vec![hbox(vec![
        glyph(0, u32::from(b'a'), 10),
        Node::Tag(4),
        glyph(0, u32::from(b'b'), 10),
    ])]);
    let plain_scene = Scene::from_page(&plain, &fonts());
    let tagged_scene = Scene::from_page(&tagged, &fonts());
    assert_eq!(plain_scene.ops(), tagged_scene.ops());
}

// ----------------------------------------------------------------
// APDFShadingFillsItsForm
// ----------------------------------------------------------------

/// A form, its shading resource and its use, the way pgf's dvipdfmx driver
/// writes them.
fn shading_specials(name: &str) -> Vec<Node> {
    vec![
        Node::special(format!("pdf:bxobj @{name} width 50pt height 20pt").into_bytes()),
        Node::special(
            b"pdf:put @resources << /Shading << /Sh << /ShadingType 2 \
              /ColorSpace /DeviceRGB /Coords [0 0 50 0] \
              /Function << /FunctionType 2 /C0 [1 0 0] /C1 [0 0 1] /N 1 >> >> >> >>"
                .to_vec(),
        ),
        Node::special(b"pdf:code /Sh sh".to_vec()),
        Node::special(b"pdf:exobj".to_vec()),
        Node::special(format!("pdf:uxobj @{name}").into_bytes()),
    ]
}

#[test]
fn rule_success_a_pdf_shading_fills_its_form() {
    // dvipdfmx draws a shading as a form: a box, a resource naming the
    // shading, a `sh` that paints it, and a `uxobj` that places the form at
    // the cursor.  The form's own space has its origin at the box's lower
    // left corner and y up, and the scene grows down, so the shading's axis
    // and the box are both read against the box's height.
    let body = page(vec![hbox(
        std::iter::once(glyph(0, u32::from(b'a'), 10))
            .chain(shading_specials("pgfshade1"))
            .collect(),
    )]);
    let scene = Scene::from_page(&body, &fonts());
    let mut ops = scene
        .ops()
        .iter()
        .filter(|op| !matches!(op, Op::Text { .. }));
    let Some(Op::Group {
        matrix, opacity, ..
    }) = ops.next()
    else {
        panic!("the form is not a group: {:?}", scene.ops());
    };
    assert_eq!(*opacity, 1.0);
    // The box's lower left corner is the cursor -- ten scaled points right
    // of the page's, on the baseline -- and its top edge is 20 pt above it.
    // A matrix is written in big points, which is what the writer's
    // coordinates are: 20 TeX points are 19.925 of them.
    let per_bp = 65_536.0 * 7227.0 / 7200.0;
    assert_eq!(
        *matrix,
        [1.0, 0.0, 0.0, 1.0, 10.0 / per_bp, -20.0 * 65_536.0 / per_bp],
        "the form's placement"
    );
    let Some(Op::Path {
        start,
        segments,
        shading,
        ..
    }) = ops.next()
    else {
        panic!("the form does not paint: {:?}", scene.ops());
    };
    // The box in the form's space: 0,0 at its top left, y down.
    assert_eq!((start.x, start.y), (0, 0));
    assert!(matches!(segments[0], prelum_scene::Segment::Line(p) if p.x == 50 * PT && p.y == 0));
    assert!(matches!(segments[2], prelum_scene::Segment::Line(p) if p.x == 0 && p.y == 20 * PT));
    let Some(prelum_scene::Shading::Linear { from, to, stops }) = shading.as_deref() else {
        panic!("the box is not shaded: {shading:?}");
    };
    // The coords [0 0 50 0] against a 20 pt box: the axis runs along the
    // box's bottom edge, 20 pt below the local origin.
    // The coords are in big points and the box in TeX points, so the axis
    // reaches just past the box's width, as it does in the corpus.
    assert_eq!((from.x, from.y), (0, 20 * PT));
    assert_eq!((to.x, to.y), ((50.0 * per_bp).round() as i32, 20 * PT));
    assert_eq!(
        *stops,
        vec![
            (0.0, prelum_scene::Colour::Rgb(255, 0, 0)),
            (1.0, prelum_scene::Colour::Rgb(0, 0, 255)),
        ]
    );
    assert!(
        matches!(ops.next(), Some(Op::EndGroup { .. })),
        "the group is closed"
    );
}

#[test]
fn rule_failure_a_form_no_use_names_draws_nothing() {
    // A soft mask is a form that only a resource dictionary names: it is
    // never placed, so its content is not page content.
    let body = page(vec![hbox(vec![
        glyph(0, u32::from(b'a'), 10),
        Node::special(b"pdf:bxobj @pgfsmask1 width 50pt height 20pt".to_vec()),
        Node::special(b"pdf:code q".to_vec()),
        Node::special(b"pdf:uxobj @pgfshade1".to_vec()),
        Node::special(b"pdf:code Q".to_vec()),
        Node::special(b"pdf:exobj".to_vec()),
    ])]);
    let scene = Scene::from_page(&body, &fonts());
    assert!(
        !scene
            .ops()
            .iter()
            .any(|op| matches!(op, Op::Path { .. } | Op::Group { .. })),
        "{:?}",
        scene.ops()
    );
}

#[test]
fn rule_success_a_special_in_a_vertical_list_is_drawn() {
    // dvips reads a special where it sits in the page, and pgf puts a
    // shading's use inside a vertical box that holds little else.  A walk
    // that only looks at horizontal lists leaves the shading out.
    let body = page(vec![Node::VList(VList::packed(
        vec![Node::special(
            b"ps: 0 0 moveto 10 0 lineto stroke".to_vec(),
        )],
        Target::Natural,
        0,
    ))]);
    let scene = Scene::from_page(&body, &fonts());
    assert!(
        scene.ops().iter().any(|op| matches!(op, Op::Path { .. })),
        "{:?}",
        scene.ops()
    );
}


#[test]
fn rule_success_a_right_to_left_run_is_laid_from_its_right_edge() {
    use prelum_box::DirKind;
    // A 10pt rule, a 5pt kern and a 20pt rule read left to right would put
    // the rules at 0 and 15.  Read right to left the whole run occupies the
    // same 35pt, so the first rule is the rightmost one: at 25, and the
    // second rule starts at 0.
    let list = vec![
        Node::Dir(DirKind::BeginR),
        Node::rule(10, 1, 0),
        Node::kern(5),
        Node::rule(20, 1, 0),
        Node::Dir(DirKind::EndR),
    ];
    let body = page(vec![hbox(list)]);
    let scene = Scene::from_page(&body, &fonts());
    let rects: Vec<i32> = scene
        .ops()
        .iter()
        .filter_map(|op| match op {
            Op::Rect { x, .. } => Some(*x),
            _ => None,
        })
        .collect();
    assert_eq!(rects, vec![25, 0]);
    assert!(!scene.direction_problems().any());
}

#[test]
fn rule_success_a_box_inside_a_right_to_left_run_is_not_mirrored() {
    use prelum_box::DirKind;
    // A display formula keeps its own left-to-right layout even inside an
    // RTL run: the run moves the box as a unit, not its contents.
    let inner = hbox(vec![
        Node::rule(10, 1, 0),
        Node::kern(5),
        Node::rule(20, 1, 0),
    ]);
    let outer = hbox(vec![
        Node::Dir(DirKind::BeginR),
        inner,
        Node::Dir(DirKind::EndR),
    ]);
    let body = page(vec![hbox(vec![outer])]);
    let scene = Scene::from_page(&body, &fonts());
    let rects: Vec<i32> = scene
        .ops()
        .iter()
        .filter_map(|op| match op {
            Op::Rect { x, .. } => Some(*x),
            _ => None,
        })
        .collect();
    assert_eq!(rects, vec![0, 15]);
}

#[test]
fn rule_failure_unmatched_direction_directives_are_reported() {
    use prelum_box::DirKind;
    // `\beginL\endL\endL`: one end closes nothing.  The report is e-TeX's
    // `\endL or \endR problem (0 missing, 1 extra)` (etex.ch:3979-3984).
    let list = vec![
        Node::Dir(DirKind::BeginL),
        Node::Dir(DirKind::EndL),
        Node::Dir(DirKind::EndL),
    ];
    let body = page(vec![hbox(list)]);
    let scene = Scene::from_page(&body, &fonts());
    let problems = scene.direction_problems();
    assert_eq!((problems.missing, problems.extra), (0, 1));
    assert_eq!(
        problems.report().as_deref(),
        Some("\\endL or \\endR problem (0 missing, 1 extra)")
    );
    // An open run never closed is the other half of the count.
    let open = page(vec![hbox(vec![Node::Dir(DirKind::BeginR)])]);
    let scene = Scene::from_page(&open, &fonts());
    let problems = scene.direction_problems();
    assert_eq!((problems.missing, problems.extra), (1, 0));
}


#[test]
fn rule_success_a_letterspaced_font_shifts_the_glyph_half_its_extra_width() {
    // pdfTeX's letterspaced font widens the glyph's box by delta and moves
    // the ink right by half of it (pdftex.web:17724-17793): a 110sp glyph
    // box with delta 10 starts its ink at 5.
    let mut sources = fonts();
    sources[0].shift = 5;
    let body = page(vec![hbox(vec![glyph(0, u32::from(b'A'), 110)])]);
    let scene = Scene::from_page(&body, &sources);
    match texts(&scene)[0] {
        Op::Text { x, width, glyphs, .. } => {
            assert_eq!(*x, 5);
            assert_eq!(*width, 110);
            assert_eq!(glyphs[0].advance, 110);
        }
        other => panic!("expected text, got {other:?}"),
    }
}

#[test]
fn rule_success_a_replayed_ps_form_emits_independent_paths() {
    // A transparency group form is defined once and placed twice.  The
    // interpreter shares the stored form paths across placements; each
    // placement still becomes its own scene op with its own segments.
    let body = page(vec![hbox(vec![
        Node::special(b"ps: mark /_objdef {pgfxform@1} /BP pdfmark".to_vec()),
        Node::special(b"ps: 0 0 moveto 10 0 lineto 10 10 lineto stroke".to_vec()),
        Node::special(b"ps: mark /EP pdfmark".to_vec()),
        Node::special(b"ps: mark {pgfxform@1} /SP pdfmark".to_vec()),
        Node::special(b"ps: mark {pgfxform@1} /SP pdfmark".to_vec()),
    ])]);
    let scene = Scene::from_page(&body, &fonts());
    let paths: Vec<&Op> = scene
        .ops()
        .iter()
        .filter(|op| matches!(op, Op::Path { .. }))
        .collect();
    assert_eq!(paths.len(), 2, "{:?}", scene.ops());
    let (Op::Path { segments: first, .. }, Op::Path { segments: second, .. }) =
        (paths[0], paths[1])
    else {
        unreachable!()
    };
    assert_eq!(first, second);
    assert_ne!(
        first.as_ptr(),
        second.as_ptr(),
        "each placement owns its own segment buffer"
    );
    let groups = scene
        .ops()
        .iter()
        .filter(|op| matches!(op, Op::Group { .. }))
        .count();
    let ends = scene
        .ops()
        .iter()
        .filter(|op| matches!(op, Op::EndGroup { .. }))
        .count();
    assert_eq!((groups, ends), (2, 2));
}

#[test]
fn rule_success_a_replayed_pdf_form_emits_independent_ops() {
    // A `pdf:` form can likewise be placed more than once; placing it copies
    // the stored ops directly into the scene without sharing storage.
    let body = page(vec![hbox(vec![
        Node::special(b"pdf:bxobj @f width 10pt height 5pt".to_vec()),
        Node::special(b"pdf:code 0 0 m 10 0 l 10 5 l h f".to_vec()),
        Node::special(b"pdf:exobj".to_vec()),
        Node::special(b"pdf:uxobj @f".to_vec()),
        Node::special(b"pdf:uxobj @f".to_vec()),
    ])]);
    let scene = Scene::from_page(&body, &fonts());
    let paths: Vec<&Op> = scene
        .ops()
        .iter()
        .filter(|op| matches!(op, Op::Path { .. }))
        .collect();
    assert_eq!(paths.len(), 2, "{:?}", scene.ops());
    let (Op::Path { segments: first, .. }, Op::Path { segments: second, .. }) =
        (paths[0], paths[1])
    else {
        unreachable!()
    };
    assert_eq!(first, second);
    assert_ne!(
        first.as_ptr(),
        second.as_ptr(),
        "each placement owns its own segment buffer"
    );
    let groups = scene
        .ops()
        .iter()
        .filter(|op| matches!(op, Op::Group { .. }))
        .count();
    let ends = scene
        .ops()
        .iter()
        .filter(|op| matches!(op, Op::EndGroup { .. }))
        .count();
    assert_eq!((groups, ends), (2, 2));
}

#[test]
fn a_box_resource_is_emitted_as_a_form_group() {
    let body = page(vec![hbox(vec![
        Node::Tag(prelum_box::BOX_RESOURCE_TAG),
        hbox(vec![glyph(0, u32::from(b'A'), 10 * PT)]),
    ])]);
    let scene = Scene::from_page(&body, &fonts());
    let kinds: Vec<&str> = scene
        .ops()
        .iter()
        .map(|op| match op {
            Op::Group { .. } => "group",
            Op::EndGroup { .. } => "end",
            Op::Text { .. } => "text",
            _ => "other",
        })
        .collect();
    assert_eq!(&kinds[..3], ["group", "text", "end"]);
}
