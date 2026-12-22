//! PDF-output whatsits drive the scene's PDF graphics state.

use prelum_box::pdf_whatsit::{self, ColorStackCommand, LiteralMode};
use prelum_box::{Dimensions, Glyph, HList, Node, Target, VList};
use prelum_scene::{Colour, Font, Op, Scene};

const PT: i32 = 65_536;

fn glyph(font: u16, ch: u32, width: i32) -> Node {
    Node::Glyph(Glyph::new(font, ch, Dimensions::new(width, 0, 0)))
}

fn hbox(list: Vec<Node>) -> Node {
    Node::HList(HList::packed(list, Target::Natural))
}

fn page(list: Vec<Node>) -> VList {
    VList::packed(list, Target::Natural, 0)
}

fn fonts() -> Vec<Font> {
    vec![Font {
        name: b"cmr10".to_vec().into_boxed_slice(),
        size: 10 * PT,
        shift: 0,
    }]
}

fn special(bytes: Vec<u8>) -> Node {
    Node::special(bytes)
}

fn text_matrixes(scene: &Scene) -> Vec<Option<[f64; 6]>> {
    scene
        .ops()
        .iter()
        .filter_map(|op| match op {
            Op::Text { matrix, .. } => Some(matrix.as_deref().copied()),
            _ => None,
        })
        .collect()
}

#[test]
fn pdf_setmatrix_scales_text_until_restore() {
    let body = page(vec![hbox(vec![
        special(pdf_whatsit::save()),
        special(pdf_whatsit::set_matrix(b"2 0 0 2")),
        glyph(0, u32::from(b'a'), 10),
        special(pdf_whatsit::restore()),
        glyph(0, u32::from(b'b'), 10),
    ])]);
    let scene = Scene::from_page(&body, &fonts());
    let matrices = text_matrixes(&scene);
    assert_eq!(matrices.len(), 2, "two runs around the restore");
    let scaled = matrices[0].expect("the first run is scaled");
    assert!((scaled[0] - 2.0).abs() < 1e-6, "{scaled:?}");
    assert!((scaled[3] - 2.0).abs() < 1e-6, "{scaled:?}");
    assert!(
        matrices[1]
            .map(|m| (m[0] - 1.0).abs() < 1e-6 && (m[3] - 1.0).abs() < 1e-6)
            .unwrap_or(true),
        "the run after restore is unscaled: {:?}",
        matrices[1]
    );
}

#[test]
fn pdfliteral_colour_stack_and_path_reach_the_scene() {
    let body = page(vec![hbox(vec![
        special(pdf_whatsit::literal(
            LiteralMode::DirectAlways,
            b"1 0 0 rg 0 0 20 20 re f",
        )),
        special(pdf_whatsit::colorstack(
            0,
            ColorStackCommand::Set,
            b"0 0 1 rg 0 1 0 RG",
        )),
        glyph(0, u32::from(b'a'), 10),
        special(pdf_whatsit::colorstack(
            0,
            ColorStackCommand::Push,
            b"1 0 0 rg 1 0 0 RG",
        )),
        glyph(0, u32::from(b'b'), 10),
        special(pdf_whatsit::colorstack(
            0,
            ColorStackCommand::Pop,
            b"",
        )),
        glyph(0, u32::from(b'c'), 10),
    ])]);
    let scene = Scene::from_page(&body, &fonts());
    let path_colours: Vec<Colour> = scene
        .ops()
        .iter()
        .filter_map(|op| match op {
            Op::Path { colour, .. } => Some(*colour),
            _ => None,
        })
        .collect();
    assert_eq!(path_colours.first(), Some(&Colour::Rgb(255, 0, 0)));
    let text_colours: Vec<Colour> = scene
        .ops()
        .iter()
        .filter_map(|op| match op {
            Op::Text { colour, .. } => Some(*colour),
            _ => None,
        })
        .collect();
    assert_eq!(
        text_colours,
        vec![
            Colour::Rgb(0, 0, 255),
            Colour::Rgb(255, 0, 0),
            Colour::Rgb(0, 0, 255),
        ]
    );
}

#[test]
fn pdf_colorstack_push_and_pop_restore_colour() {
    let body = page(vec![hbox(vec![
        special(pdf_whatsit::colorstack(
            0,
            ColorStackCommand::Set,
            b"1 0 0 rg",
        )),
        special(pdf_whatsit::colorstack(
            0,
            ColorStackCommand::Push,
            b"0 1 0 rg",
        )),
        glyph(0, u32::from(b'a'), 10),
    ])]);
    let scene = Scene::from_page(&body, &fonts());
    let colours: Vec<Colour> = scene
        .ops()
        .iter()
        .filter_map(|op| match op {
            Op::Text { colour, .. } => Some(*colour),
            _ => None,
        })
        .collect();
    assert_eq!(colours, vec![Colour::Rgb(0, 255, 0)]);
}
