//! Decoder for the private image whatsit emitted by the engine's
//! `\pdfrefximage` and XeTeX picture primitives.
//!
//! The payload is binary because it carries the file's bytes.  The layout is
//! shared by convention with `prelum-expand` (which cannot depend on the
//! scene layer); both sides document it beside the encoder/decoder.

const PREFIX: &[u8] = b"\0prelum-image\0";

pub(crate) struct Decoded<'a> {
    pub(crate) mime: &'static str,
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) depth: i32,
    pub(crate) page: i32,
    #[allow(dead_code)]
    pub(crate) path: &'a [u8],
    pub(crate) data: &'a [u8],
}

fn read_u32(bytes: &[u8], at: &mut usize) -> Option<u32> {
    let slice = bytes.get(*at..*at + 4)?;
    *at += 4;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32(bytes: &[u8], at: &mut usize) -> Option<i32> {
    Some(read_u32(bytes, at)? as i32)
}

pub(crate) fn decode(bytes: &[u8]) -> Option<Decoded<'_>> {
    let rest = bytes.strip_prefix(PREFIX)?;
    let (&tag, body) = rest.split_first()?;
    let mime = match tag {
        0 => "image/png",
        1 => "image/jpeg",
        2 => "application/pdf",
        _ => return None,
    };
    let mut at = 0;
    let width = read_i32(body, &mut at)?;
    let height = read_i32(body, &mut at)?;
    let depth = read_i32(body, &mut at)?;
    let page = read_i32(body, &mut at)?;
    let path_len = usize::try_from(read_u32(body, &mut at)?).ok()?;
    let path_end = at.checked_add(path_len)?;
    let path = body.get(at..path_end)?;
    at = path_end;
    let data_len = usize::try_from(read_u32(body, &mut at)?).ok()?;
    let data_end = at.checked_add(data_len)?;
    let data = body.get(at..data_end)?;
    if data_end != body.len() {
        return None;
    }
    Some(Decoded {
        mime,
        width,
        height,
        depth,
        page,
        path,
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(tag: u8, width: i32, height: i32, depth: i32, page: i32, path: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = PREFIX.to_vec();
        out.push(tag);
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
    fn known_magic_decodes_fields_and_payload() {
        let bytes = encode(1, 10, 20, 0, 2, b"a.jpg", b"jpeg");
        let image = decode(&bytes).expect("decodes");
        assert_eq!(image.mime, "image/jpeg");
        assert_eq!((image.width, image.height, image.depth, image.page), (10, 20, 0, 2));
        assert_eq!(image.path, b"a.jpg");
        assert_eq!(image.data, b"jpeg");
        assert!(decode(&bytes[..bytes.len() - 1]).is_none());
        assert!(decode(b"not-an-image").is_none());
    }
}
