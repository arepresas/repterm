//! Headless tests for opt-in Kitty graphics protocol parsing and limits.

use egui_term::{
    BackendSettings, ImageAnchor, ImageFilter, ImageProtocol, ImageSegment, ImageStore,
    MAX_IMAGE_DIMENSION,
};

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn decode_base64(input: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut accumulator = 0u32;
    let mut bits = 0u8;
    for byte in input.bytes() {
        if byte == b'=' {
            break;
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        accumulator = (accumulator << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((accumulator >> bits) & 0xff) as u8);
        }
    }
    out
}

fn run(data: &[u8], store: &mut ImageStore) -> (Vec<String>, bool, usize) {
    let mut protocol = ImageProtocol::new();
    let mut filter = ImageFilter::new();
    let mut replies = Vec::new();
    let mut changed = false;
    let mut text = 0usize;
    filter.feed(data, |segment| match segment {
        ImageSegment::Text(bytes) => text += bytes.len(),
        ImageSegment::Kitty(payload) => {
            changed |= protocol.handle(
                payload,
                ImageAnchor { line: 2, column: 3 },
                store,
                |reply| replies.push(String::from_utf8_lossy(reply).into_owned()),
            );
        }
    });
    (replies, changed, text)
}

fn raw_command(action: char, width: u32, height: u32) -> Vec<u8> {
    let payload = encode_base64(&[255, 0, 0, 255, 0, 255, 0, 255]);
    format!("\x1b_Ga={action},f=32,t=d,i=7,s={width},v={height};{payload}\x1b\\").into_bytes()
}

#[test]
fn images_are_opt_in_by_default() {
    assert!(!BackendSettings::default().images_enabled);
}

#[test]
fn filter_removes_graphics_but_preserves_text() {
    let mut filter = ImageFilter::new();
    let mut text = Vec::new();
    let mut images = Vec::new();
    for part in [b"before\x1b".as_slice(), b"_Ga=q,i=1", b"\x1b\\after"] {
        filter.feed(part, |segment| match segment {
            ImageSegment::Text(bytes) => text.extend_from_slice(bytes),
            ImageSegment::Kitty(payload) => images.push(payload.to_vec()),
        });
    }
    assert_eq!(text, b"beforeafter");
    assert_eq!(images, vec![b"a=q,i=1".to_vec()]);
}

#[test]
fn representative_raw_and_png_images_decode_and_render() {
    let mut store = ImageStore::new();
    let (replies, changed, _) = run(&raw_command('T', 2, 1), &mut store);
    assert!(changed);
    assert!(replies.iter().any(|reply| reply.ends_with(";OK\x1b\\")));
    let images = store.renderables(0, 10, 20);
    assert_eq!(images.len(), 1);
    assert_eq!((images[0].image.width, images[0].image.height), (2, 1));
    assert_eq!(
        images[0].image.pixels.as_ref(),
        &[255, 0, 0, 255, 0, 255, 0, 255]
    );
    assert_eq!((images[0].line, images[0].column), (2, 3));

    let png = decode_base64(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==",
    );
    let command = format!("\x1b_Ga=T,f=100,t=d,i=9;{}\x1b\\", encode_base64(&png));
    let mut png_store = ImageStore::new();
    let (replies, changed, _) = run(command.as_bytes(), &mut png_store);
    assert!(changed, "{replies:?}");
    let images = png_store.renderables(0, 10, 10);
    assert_eq!(images.len(), 1);
    assert_eq!((images[0].image.width, images[0].image.height), (1, 1));
    assert_eq!(images[0].image.pixels.len(), 4);
}

#[test]
fn chunked_transmissions_are_bounded_and_assembled() {
    let rgba = encode_base64(&[1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255]);
    let (first, rest) = rgba.split_at(8);
    let mut data = Vec::new();
    data.extend_from_slice(format!("\x1b_Ga=T,f=32,t=d,i=3,s=2,v=2,m=1;{first}\x1b\\").as_bytes());
    data.extend_from_slice(format!("\x1b_Gm=0;{rest}\x1b\\").as_bytes());
    let mut store = ImageStore::new();
    let (_, changed, _) = run(&data, &mut store);
    assert!(changed);
    assert_eq!(store.image_count(), 1);
    assert_eq!(store.placement_count(), 1);
}

#[test]
fn malformed_oversized_and_unsupported_images_are_rejected() {
    let mut store = ImageStore::new();
    for command in [
        b"\x1b_Ga=T,f=32,t=d,i=41,s=2,v=1;@@@@\x1b\\".as_slice(),
        b"\x1b_Ga=T,f=32,t=d,i=42,s=0,v=1;AAAA\x1b\\".as_slice(),
        b"\x1b_Ga=T,f=24,t=f,i=43,s=1,v=1;AAAA\x1b\\".as_slice(),
        b"\x1b_Ga=T,f=24,t=d,i=44,s=1,v=2;AAAA\x1b\\".as_slice(),
        b"\x1b_Ga=f,i=1\x1b\\".as_slice(),
    ] {
        let (replies, changed, _) = run(command, &mut store);
        assert!(!changed);
        assert!(replies.iter().any(|reply| reply.contains("EINVAL")));
    }
    let (_, changed, _) = run(&raw_command('T', MAX_IMAGE_DIMENSION + 1, 1), &mut store);
    assert!(!changed);
    assert_eq!(store.image_count(), 0);

    let (_, changed, _) = run(b"\x1b_Ga=T,f=32,t=d,s=1,v=4;AAAA\x1b\\", &mut store);
    assert!(!changed);
    assert_eq!(store.image_count(), 0);
}

#[test]
fn queries_reply_and_delete_frees_memory() {
    let mut store = ImageStore::new();
    let (replies, changed, _) = run(b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\", &mut store);
    assert!(!changed);
    assert_eq!(replies, vec!["\x1b_Gi=31;OK\x1b\\".to_owned()]);

    let (_, changed, _) = run(&raw_command('T', 2, 1), &mut store);
    assert!(changed);
    assert!(store.total_bytes() > 0);
    let (_, changed, _) = run(b"\x1b_Ga=d,d=a\x1b\\", &mut store);
    assert!(changed);
    assert_eq!(store.image_count(), 1);
    assert_eq!(store.placement_count(), 0);
    assert!(store.total_bytes() > 0);
    let (_, changed, _) = run(b"\x1b_Ga=d,d=A\x1b\\", &mut store);
    assert!(changed);
    assert_eq!(store.image_count(), 0);
    assert_eq!(store.total_bytes(), 0);
}

#[test]
fn partial_cell_sizes_follow_image_aspect_ratio() {
    let pixels = encode_base64(&[10; 4 * 2 * 4]);

    let mut columns_store = ImageStore::new();
    let columns_command = format!("\x1b_Ga=T,f=32,t=d,i=20,s=4,v=2,c=4;{pixels}\x1b\\");
    let (_, changed, _) = run(columns_command.as_bytes(), &mut columns_store);
    assert!(changed);
    let rendered = columns_store.renderables(0, 10, 10);
    assert_eq!(rendered.len(), 1);
    assert_eq!((rendered[0].columns, rendered[0].rows), (4, 2));

    let mut rows_store = ImageStore::new();
    let rows_command = format!("\x1b_Ga=T,f=32,t=d,i=21,s=4,v=2,r=4;{pixels}\x1b\\");
    let (_, changed, _) = run(rows_command.as_bytes(), &mut rows_store);
    assert!(changed);
    let rendered = rows_store.renderables(0, 10, 10);
    assert_eq!(rendered.len(), 1);
    assert_eq!((rendered[0].columns, rendered[0].rows), (8, 4));
}

#[test]
fn renderables_subtract_monotonic_scroll_offset() {
    let mut store = ImageStore::new();
    let (_, changed, _) = run(&raw_command('T', 2, 1), &mut store);
    assert!(changed);
    let rendered = store.renderables(1, 10, 20);
    assert_eq!(rendered.len(), 1);
    assert_eq!(rendered[0].line, 1);
}

#[test]
fn image_sequences_do_not_reach_terminal_selection_text() {
    let mut filter = ImageFilter::new();
    let mut text = Vec::new();
    filter.feed(
        b"hello \x1b_Ga=T,f=32,t=d,s=1,v=1;/////w==\x1b\\world",
        |segment| {
            if let ImageSegment::Text(bytes) = segment {
                text.extend_from_slice(bytes);
            }
        },
    );
    assert_eq!(text, b"hello world");
}
