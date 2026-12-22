//! Image inclusion through `psfile=`/`epsfile=` specials.

use prelum_box::{Dimensions, Glyph, HList, Node, Target, VList};
use prelum_scene::{Font, Op, Scene};

const PT: i32 = 65_536;
const SP_PER_BP: f64 = 65_536.0 * 7227.0 / 7200.0;

fn page_with(specials: &[&[u8]]) -> VList {
    let mut list = vec![Node::Glyph(Glyph::new(
        0,
        u32::from(b'a'),
        Dimensions::new(5 * PT, 10 * PT, 0),
    ))];
    for special in specials {
        list.push(Node::special(special.to_vec()));
    }
    VList::packed(
        vec![Node::HList(HList::packed(list, Target::Natural))],
        Target::Natural,
        0,
    )
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "prelum-scene-images-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn scene_with(dir: &std::path::Path, page: &VList) -> Scene {
    let fonts: Vec<Font> = Vec::new();
    let mut scene = Scene::default();
    scene.add_input_dir(dir);
    scene.push_page(page, &fonts);
    scene
}

fn image_ops(scene: &Scene) -> Vec<&Op> {
    scene
        .ops()
        .iter()
        .filter(|op| matches!(op, Op::Image { .. }))
        .collect()
}

fn tiny_jpeg(width: u16, height: u16) -> Vec<u8> {
    let mut data = vec![0xff, 0xd8, 0xff, 0xc0, 0x00, 0x0b, 0x08];
    data.extend_from_slice(&height.to_be_bytes());
    data.extend_from_slice(&width.to_be_bytes());
    data.extend_from_slice(&[0x01, 0x01, 0x11, 0x00, 0xff, 0xd9]);
    data
}

fn ascii85_encode(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(4) {
        let mut group = [0u8; 4];
        group[..chunk.len()].copy_from_slice(chunk);
        let mut value = u64::from(u32::from_be_bytes(group));
        if chunk.len() == 4 && value == 0 {
            out.push('z');
            continue;
        }
        let mut digits = [0u8; 5];
        for digit in digits.iter_mut().rev() {
            *digit = (value % 85) as u8 + b'!';
            value /= 85;
        }
        for &digit in &digits[..chunk.len() + 1] {
            out.push(char::from(digit));
        }
    }
    out
}

#[test]
fn rule_success_top_level_psfile_reads_a_raw_png() {
    let png = micro_gs::png::rgb(
        2,
        3,
        &[
            255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0, 0, 255, 255, 255, 0, 255,
        ],
    );
    let dir = temp_dir("raw-png");
    std::fs::write(dir.join("tiny.png"), &png).expect("write png");
    let page = page_with(&[b"psfile=\"tiny.png\""]);
    let scene = scene_with(&dir, &page);
    let _ = std::fs::remove_dir_all(&dir);
    let images = image_ops(&scene);
    assert_eq!(images.len(), 1, "{:?}", scene.ops());
    let Op::Image {
        origin,
        u,
        v,
        data,
        mime,
        interpolate,
        ..
    } = images[0]
    else {
        unreachable!()
    };
    assert_eq!(*mime, "image/png");
    assert!(!*interpolate);
    assert_eq!(&**data, png.as_slice());
    let width = (2.0 * SP_PER_BP).round() as i32;
    let height = (3.0 * SP_PER_BP).round() as i32;
    assert_eq!(u.x, width);
    assert_eq!(u.y, 0);
    assert_eq!(v.x, 0);
    assert_eq!(v.y, height);
    assert_eq!(origin.x, 5 * PT);
    assert_eq!(origin.y, 10 * PT - height);
}

#[test]
fn rule_success_top_level_epsfile_reads_a_raw_jpeg() {
    let jpeg = tiny_jpeg(3, 2);
    let dir = temp_dir("raw-jpeg");
    std::fs::write(dir.join("tiny.jpg"), &jpeg).expect("write jpeg");
    let page = page_with(&[b"EPSFILE=\"tiny.jpg\""]);
    let scene = scene_with(&dir, &page);
    let _ = std::fs::remove_dir_all(&dir);
    let images = image_ops(&scene);
    assert_eq!(images.len(), 1, "{:?}", scene.ops());
    let Op::Image {
        origin,
        u,
        v,
        data,
        mime,
        interpolate,
        ..
    } = images[0]
    else {
        unreachable!()
    };
    assert_eq!(*mime, "image/jpeg");
    assert!(!*interpolate);
    assert_eq!(&**data, jpeg.as_slice());
    let width = (3.0 * SP_PER_BP).round() as i32;
    let height = (2.0 * SP_PER_BP).round() as i32;
    assert_eq!((u.x, u.y), (width, 0));
    assert_eq!((v.x, v.y), (0, height));
    assert_eq!(origin.x, 5 * PT);
    assert_eq!(origin.y, 10 * PT - height);
}

#[test]
fn rule_success_epsfile_keeps_explicit_rwi_rhi_geometry() {
    let png = micro_gs::png::rgb(2, 2, &[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]);
    let dir = temp_dir("epsfile-size");
    std::fs::write(dir.join("tiny.png"), &png).expect("write png");
    let page = page_with(&[b"epsfile=\"tiny.png\" rwi=1000 rhi=500"]);
    let scene = scene_with(&dir, &page);
    let _ = std::fs::remove_dir_all(&dir);
    let images = image_ops(&scene);
    assert_eq!(images.len(), 1, "{:?}", scene.ops());
    let Op::Image { origin, u, v, .. } = images[0] else {
        unreachable!()
    };
    let width = (100.0 * SP_PER_BP).round() as i32;
    let height = (50.0 * SP_PER_BP).round() as i32;
    assert_eq!((u.x, u.y), (width, 0));
    assert_eq!((v.x, v.y), (0, height));
    assert_eq!(origin.x, 5 * PT);
    assert_eq!(origin.y, 10 * PT - height);
}

#[test]
fn rule_success_a_ps_special_keeps_epsfile_parameters_and_scale() {
    let png = micro_gs::png::rgb(2, 2, &[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]);
    let dir = temp_dir("ps-epsfile");
    std::fs::write(dir.join("tiny.png"), &png).expect("write png");
    let page = page_with(&[b"ps: epsfile=\"tiny.png\" hscale=2 vscale=2 @beginspecial"]);
    let scene = scene_with(&dir, &page);
    let _ = std::fs::remove_dir_all(&dir);
    let images = image_ops(&scene);
    assert_eq!(images.len(), 1, "{:?}", scene.ops());
    let Op::Image { origin, u, v, .. } = images[0] else {
        unreachable!()
    };
    let side = (4.0 * SP_PER_BP).round() as i32;
    assert_eq!((u.x, u.y), (side, 0));
    assert_eq!((v.x, v.y), (0, side));
    assert_eq!(origin.x, 5 * PT);
    assert_eq!(origin.y, 10 * PT - side);
}

#[test]
fn rule_success_top_level_epsfile_reads_an_eps_wrapper() {
    let png = micro_gs::png::rgb(2, 2, &[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]);
    let body = ascii85_encode(&png);
    let eps = format!(
        "%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 2 2\n\
         %%BeginBinary: {}\nbeginimage\n{}~>\n%%EndBinary\nshowpage\n",
        body.len(),
        body
    );
    let dir = temp_dir("eps-wrapper");
    std::fs::write(dir.join("tiny.eps"), eps.as_bytes()).expect("write eps");
    let page = page_with(&[b"epsfile=\"tiny.eps\" rwi=1000 rhi=500"]);
    let scene = scene_with(&dir, &page);
    let _ = std::fs::remove_dir_all(&dir);
    let images = image_ops(&scene);
    assert_eq!(images.len(), 1, "{:?}", scene.ops());
    let Op::Image { origin, u, v, data, mime, .. } = images[0] else {
        unreachable!()
    };
    assert_eq!(*mime, "image/png");
    assert_eq!(&**data, png.as_slice());
    let width = (100.0 * SP_PER_BP).round() as i32;
    let height = (50.0 * SP_PER_BP).round() as i32;
    assert_eq!((u.x, u.y), (width, 0));
    assert_eq!((v.x, v.y), (0, height));
    assert_eq!(origin.x, 5 * PT);
    assert_eq!(origin.y, 10 * PT - height);
}

#[test]
fn rule_failure_malformed_image_specials_draw_nothing() {
    let dir = temp_dir("malformed");
    std::fs::write(
        dir.join("bad.png"),
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x00",
    )
    .expect("write bad png");
    std::fs::write(dir.join("bad.jpg"), b"\xff\xd8\xff\xc0\x00").expect("write bad jpeg");
    let page = page_with(&[b"psfile=\"bad.png\"", b"epsfile=\"bad.jpg\""]);
    let scene = scene_with(&dir, &page);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        image_ops(&scene).is_empty(),
        "malformed images should not become ops: {:?}",
        scene.ops()
    );
}

fn tiny_pdf(objects: &[&str], encrypt: bool) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", index + 1, object).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    let extra = if encrypt {
        " /Encrypt 4 0 R /ID [<000102030405060708090A0B0C0D0E0F> <000102030405060708090A0B0C0D0E0F>]"
    } else {
        ""
    };
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R{} >>\nstartxref\n{}\n%%EOF\n",
            objects.len() + 1,
            extra,
            xref
        )
        .as_bytes(),
    );
    out
}

fn encrypted_pdf() -> Vec<u8> {
    const HEX64: &str = "000102030405060708090A0B0C0D0E0F101112131415161718191A1B1C1D1E1F";
    let encrypt = format!(
        "<< /Filter /Standard /V 1 /R 2 /O <{HEX64}> /U <{HEX64}> /P -4 >>"
    );
    tiny_pdf(
        &[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10 10] >>",
            &encrypt,
        ],
        true,
    )
}

#[test]
fn rule_success_top_level_psfile_reads_a_raw_pdf() {
    let pdf = tiny_pdf(
        &[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 120 60] >>",
        ],
        false,
    );
    let dir = temp_dir("raw-pdf-psfile");
    std::fs::write(dir.join("tiny.pdf"), &pdf).expect("write pdf");
    let page = page_with(&[b"psfile=\"tiny.pdf\""]);
    let scene = scene_with(&dir, &page);
    let _ = std::fs::remove_dir_all(&dir);
    let images = image_ops(&scene);
    assert_eq!(images.len(), 1, "{:?}", scene.ops());
    let Op::Image {
        origin,
        u,
        v,
        data,
        mime,
        interpolate,
        ..
    } = images[0]
    else {
        unreachable!()
    };
    assert_eq!(*mime, "application/pdf");
    assert!(!*interpolate);
    assert_eq!(&**data, pdf.as_slice());
    let width = (120.0 * SP_PER_BP).round() as i32;
    let height = (60.0 * SP_PER_BP).round() as i32;
    assert_eq!((u.x, u.y), (width, 0));
    assert_eq!((v.x, v.y), (0, height));
    assert_eq!(origin.x, 5 * PT);
    assert_eq!(origin.y, 10 * PT - height);
}

#[test]
fn rule_success_top_level_epsfile_reads_a_raw_pdf_with_crop_box() {
    let pdf = tiny_pdf(
        &[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 100 80] >>",
            "<< /Type /Page /Parent 2 0 R /CropBox [10 10 90 70] >>",
        ],
        false,
    );
    let dir = temp_dir("raw-pdf-epsfile");
    std::fs::write(dir.join("tiny.pdf"), &pdf).expect("write pdf");
    let page = page_with(&[b"EPSFILE=\"tiny.pdf\""]);
    let scene = scene_with(&dir, &page);
    let _ = std::fs::remove_dir_all(&dir);
    let images = image_ops(&scene);
    assert_eq!(images.len(), 1, "{:?}", scene.ops());
    let Op::Image {
        origin,
        u,
        v,
        data,
        mime,
        interpolate,
        ..
    } = images[0]
    else {
        unreachable!()
    };
    assert_eq!(*mime, "application/pdf");
    assert!(!*interpolate);
    assert_eq!(&**data, pdf.as_slice());
    let width = (80.0 * SP_PER_BP).round() as i32;
    let height = (60.0 * SP_PER_BP).round() as i32;
    assert_eq!((u.x, u.y), (width, 0));
    assert_eq!((v.x, v.y), (0, height));
    assert_eq!(origin.x, 5 * PT);
    assert_eq!(origin.y, 10 * PT - height);
}

#[test]
fn rule_success_pdf_epsfile_keeps_explicit_rwi_rhi_geometry() {
    let pdf = tiny_pdf(
        &[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 50] >>",
        ],
        false,
    );
    let dir = temp_dir("pdf-size");
    std::fs::write(dir.join("tiny.pdf"), &pdf).expect("write pdf");
    let page = page_with(&[b"epsfile=\"tiny.pdf\" rwi=1000 rhi=500"]);
    let scene = scene_with(&dir, &page);
    let _ = std::fs::remove_dir_all(&dir);
    let images = image_ops(&scene);
    assert_eq!(images.len(), 1, "{:?}", scene.ops());
    let Op::Image { origin, u, v, data, mime, .. } = images[0] else {
        unreachable!()
    };
    assert_eq!(*mime, "application/pdf");
    assert_eq!(&**data, pdf.as_slice());
    let width = (100.0 * SP_PER_BP).round() as i32;
    let height = (50.0 * SP_PER_BP).round() as i32;
    assert_eq!((u.x, u.y), (width, 0));
    assert_eq!((v.x, v.y), (0, height));
    assert_eq!(origin.x, 5 * PT);
    assert_eq!(origin.y, 10 * PT - height);
}

#[test]
fn rule_success_a_ps_special_pdf_keeps_explicit_box_and_scale() {
    let pdf = tiny_pdf(
        &[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 50] >>",
        ],
        false,
    );
    let dir = temp_dir("pdf-box");
    std::fs::write(dir.join("tiny.pdf"), &pdf).expect("write pdf");
    let page = page_with(&[b"ps: psfile=\"tiny.pdf\" llx=0 lly=0 urx=10 ury=5 hscale=2 vscale=2 @beginspecial"]);
    let scene = scene_with(&dir, &page);
    let _ = std::fs::remove_dir_all(&dir);
    let images = image_ops(&scene);
    assert_eq!(images.len(), 1, "{:?}", scene.ops());
    let Op::Image { origin, u, v, data, mime, interpolate, .. } = images[0] else {
        unreachable!()
    };
    assert_eq!(*mime, "application/pdf");
    assert!(!*interpolate);
    assert_eq!(&**data, pdf.as_slice());
    let width = (20.0 * SP_PER_BP).round() as i32;
    let height = (10.0 * SP_PER_BP).round() as i32;
    assert_eq!((u.x, u.y), (width, 0));
    assert_eq!((v.x, v.y), (0, height));
    assert_eq!(origin.x, 5 * PT);
    assert_eq!(origin.y, 10 * PT - height);
}

#[test]
fn rule_success_pdf_without_a_box_falls_back_to_72bp() {
    let pdf = tiny_pdf(
        &[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R >>",
        ],
        false,
    );
    let dir = temp_dir("pdf-fallback");
    std::fs::write(dir.join("tiny.pdf"), &pdf).expect("write pdf");
    let page = page_with(&[b"psfile=\"tiny.pdf\""]);
    let scene = scene_with(&dir, &page);
    let _ = std::fs::remove_dir_all(&dir);
    let images = image_ops(&scene);
    assert_eq!(images.len(), 1, "{:?}", scene.ops());
    let Op::Image { origin, u, v, data, mime, .. } = images[0] else {
        unreachable!()
    };
    assert_eq!(*mime, "application/pdf");
    assert_eq!(&**data, pdf.as_slice());
    let side = (72.0 * SP_PER_BP).round() as i32;
    assert_eq!((u.x, u.y), (side, 0));
    assert_eq!((v.x, v.y), (0, side));
    assert_eq!(origin.x, 5 * PT);
    assert_eq!(origin.y, 10 * PT - side);
}

#[test]
fn rule_success_pdf_image_op_round_trips_through_the_codec() {
    let pdf = tiny_pdf(
        &[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] >>",
        ],
        false,
    );
    let dir = temp_dir("pdf-codec");
    std::fs::write(dir.join("tiny.pdf"), &pdf).expect("write pdf");
    let page = page_with(&[b"psfile=\"tiny.pdf\""]);
    let scene = scene_with(&dir, &page);
    let _ = std::fs::remove_dir_all(&dir);
    let images = image_ops(&scene);
    assert_eq!(images.len(), 1, "{:?}", scene.ops());
    assert_eq!(Op::decode(&images[0].encode()).as_ref(), Ok(images[0]));
}

#[test]
fn rule_failure_malformed_and_encrypted_pdfs_draw_nothing() {
    let no_pages = tiny_pdf(
        &[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [] /Count 0 >>",
        ],
        false,
    );
    let dir = temp_dir("pdf-malformed");
    std::fs::write(
        dir.join("garbage.pdf"),
        b"%PDF-1.7\nthis is not a valid document\n",
    )
    .expect("write garbage pdf");
    std::fs::write(dir.join("encrypted.pdf"), encrypted_pdf()).expect("write encrypted pdf");
    std::fs::write(dir.join("no-pages.pdf"), no_pages).expect("write no-pages pdf");
    let page = page_with(&[
        b"psfile=\"garbage.pdf\"",
        b"EPSFILE=\"encrypted.pdf\"",
        b"psfile=\"no-pages.pdf\"",
    ]);
    let scene = scene_with(&dir, &page);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        image_ops(&scene).is_empty(),
        "malformed PDFs should not become ops: {:?}",
        scene.ops()
    );
}

fn internal_image_payload(
    kind: u8,
    width: i32,
    height: i32,
    depth: i32,
    page: i32,
    path: &[u8],
    data: &[u8],
) -> Vec<u8> {
    let mut out = b"\0prelum-image\0".to_vec();
    out.push(kind);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&depth.to_le_bytes());
    out.extend_from_slice(&page.to_le_bytes());
    out.extend_from_slice(&(path.len() as u32).to_le_bytes());
    out.extend_from_slice(path);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    out
}

#[test]
fn rule_success_internal_image_whatsit_places_the_recorded_box() {
    let special = internal_image_payload(0, 10 * PT, 20 * PT, 5 * PT, 1, b"pic.png", b"png");
    let page = VList::packed(
        vec![Node::HList(HList {
            list: vec![Node::special(special)],
            dims: Dimensions::new(10 * PT, 20 * PT, 5 * PT),
            shift: 0,
            setting: Default::default(),
        })],
        Target::Natural,
        0,
    );
    let fonts: Vec<Font> = Vec::new();
    let scene = Scene::from_page(&page, &fonts);
    let images = image_ops(&scene);
    assert_eq!(images.len(), 1, "{:?}", scene.ops());
    let Op::Image {
        origin,
        u,
        v,
        data,
        mime,
        ..
    } = images[0]
    else {
        unreachable!()
    };
    assert_eq!(*mime, "image/png");
    assert_eq!(&**data, b"png");
    assert_eq!((origin.x, origin.y), (0, 0));
    assert_eq!((u.x, u.y), (10 * PT, 0));
    assert_eq!((v.x, v.y), (0, 25 * PT));
}

#[test]
fn rule_success_internal_pdf_image_marks_selected_pages_only() {
    let pdf = b"%PDF-1.4\n%%EOF\n";
    let page = VList::packed(
        vec![Node::HList(HList {
            list: vec![
                Node::special(internal_image_payload(
                    2,
                    10 * PT,
                    10 * PT,
                    0,
                    1,
                    b"doc.pdf",
                    pdf,
                )),
                Node::special(internal_image_payload(
                    2,
                    10 * PT,
                    10 * PT,
                    0,
                    2,
                    b"doc.pdf",
                    pdf,
                )),
            ],
            dims: Dimensions::new(20 * PT, 10 * PT, 0),
            shift: 0,
            setting: Default::default(),
        })],
        Target::Natural,
        0,
    );
    let fonts: Vec<Font> = Vec::new();
    let scene = Scene::from_page(&page, &fonts);
    let images = image_ops(&scene);
    assert_eq!(images.len(), 2, "{:?}", scene.ops());
    let Op::Image { data, mime, .. } = images[0] else {
        unreachable!()
    };
    assert_eq!(*mime, "application/pdf");
    assert_eq!(&**data, pdf);
    let Op::Image { data, .. } = images[1] else {
        unreachable!()
    };
    assert_eq!(&data[..pdf.len()], pdf);
    assert_eq!(&data[pdf.len()..], b"\n%PRELUM-PAGE:2\n");
}
