//! Test enforcement of size and memory limits for animation decoding APIs.

use image::{ImageResult, Limits};

#[cfg(feature = "gif")]
use image::codecs::gif::GifDecoder;

#[cfg(feature = "gif")]
fn gif_decode(data: &[u8], limits: Limits) -> ImageResult<()> {
    use std::io::Cursor;

    let decoder = GifDecoder::new(Cursor::new(data)).unwrap();
    let mut reader = image::ImageReader::from_decoder(Box::new(decoder));
    reader.set_limits(limits)?;

    {
        let frames = reader.into_frames();
        for result in frames {
            result?;
        }
    }
    Ok(())
}

/// Checks that the function returned `ImageError::Limits`, panics otherwise
#[track_caller]
fn assert_limit_error(res: ImageResult<()>) {
    let err = res.expect_err("The input should have been rejected because it exceeds limits");
    match err {
        image::ImageError::Limits(_) => (), // all good
        _ => panic!("Decoding failed due to an error unrelated to limits"),
    }
}

/// Each frame is the size of the image,
/// so we can just output each raw GIF frame buffer as the final composited frame
/// with no additional scratch space
#[test]
#[cfg(feature = "gif")]
fn animated_full_frame_discard() {
    let data =
        std::fs::read("tests/images/gif/anim/large-gif-anim-full-frame-replace.gif").unwrap();

    let mut limits_dimensions_too_small = Limits::default();
    limits_dimensions_too_small.max_image_width = Some(500);
    limits_dimensions_too_small.max_image_height = Some(500);
    assert_limit_error(gif_decode(&data, limits_dimensions_too_small));

    let mut limits_memory_way_too_small = Limits::default();
    // Start with a ridiculously low memory allocation cap
    limits_memory_way_too_small.max_alloc = Some(5);
    assert_limit_error(gif_decode(&data, limits_memory_way_too_small));

    let mut limits_memory_too_small = Limits::default();
    // 1000 * 1000 * 4 would be the exact size of the buffer for one RGBA frame.
    // The decoder always peaks with at least two frames in memory at the same time.
    // Set the limit a little higher than 1 frame than that it doesn't run into trivial checks
    // for output frame size, and make it run into actual buffer allocation errors.
    limits_memory_too_small.max_alloc = Some(1000 * 1000 * 5);
    assert_limit_error(gif_decode(&data, limits_memory_too_small));

    let mut limits_just_enough = Limits::default();
    limits_just_enough.max_image_height = Some(1000);
    limits_just_enough.max_image_width = Some(1000);
    // 4 for RGBA, 2 for 2 buffers kept in memory simultaneously. The reader will take half of this
    // for internal use.
    limits_just_enough.max_alloc = Some(1000 * 1000 * 4 * 6);

    gif_decode(&data, limits_just_enough)
        .expect("With these limits it should have decoded successfully");
}

/// The GIF frame does not cover the whole image, requiring additional scratch space
#[test]
#[cfg(feature = "gif")]
fn animated_frame_combine() {
    let data = std::fs::read("tests/images/gif/anim/large-gif-anim-combine.gif").unwrap();

    let mut limits_dimensions_too_small = Limits::default();
    limits_dimensions_too_small.max_image_width = Some(500);
    limits_dimensions_too_small.max_image_height = Some(500);
    assert_limit_error(gif_decode(&data, limits_dimensions_too_small));

    let mut limits_memory_way_too_small = Limits::default();
    // Start with a ridiculously low memory allocation cap
    limits_memory_way_too_small.max_alloc = Some(5);
    assert_limit_error(gif_decode(&data, limits_memory_way_too_small));

    let mut limits_memory_too_small = Limits::default();
    // 1000 * 1000 * 4 * would be the exact size of two buffers for an RGBA frame.
    // In this mode the decoder uses 2 full frames (accumulated result and the output frame)
    // plus the smaller frame size from the GIF format decoder that it composites onto the output frame.
    // So two full frames are not actually enough for decoding here.
    // Verify that this is caught.
    limits_memory_too_small.max_alloc = Some(1000 * 1000 * 4 * 2);
    assert_limit_error(gif_decode(&data, limits_memory_too_small));

    let mut limits_enough = Limits::default();
    limits_enough.max_image_height = Some(1000);
    limits_enough.max_image_width = Some(1000);
    // See above. In addition to the internal frames, the reader will also allocate so some safety
    // margin is given. Two full images, a small frame, plus the read-out buffer will take half the
    // allocation. The smaller one also accounts for the extra margin if we make it a full frame.
    limits_enough.max_alloc = Some(1000 * 1000 * 4 * 6);

    gif_decode(&data, limits_enough)
        .expect("With these limits it should have decoded successfully");
}

/// budget-set-C4: frames=3x96KiB;limit=256KiB;oversize=288KiB
///
/// Verifies that a shared importer can sequentially process frames within budget
/// when each result is released before the next, that an oversized single frame
/// is rejected without consuming budget for the next, and that holding multiple
/// frames simultaneously counts cumulative retained bytes against the limit.
#[test]
#[cfg(feature = "gif")]
fn budget_set_c4_sequential_and_oversize() {
    use std::io::Cursor;

    use image::codecs::gif::GifEncoder;
    use image::{Delay, Frame, ImageEncoder, RgbaImage};

    // Build frames: each ~96 KiB (156x157x4 ~ 95.7 KiB)
    const FRAME_W: u32 = 156;
    const FRAME_H: u32 = 157;

    // Oversize frame: ~288 KiB (271x272x4 ~ 287.9 KiB)
    const OVERSIZE_W: u32 = 271;
    const OVERSIZE_H: u32 = 272;

    fn encode_gif(frames: Vec<RgbaImage>) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut buf);
            encoder.set_repeat(image::Repeat::Infinite).unwrap();
            for img in frames {
                let frame = Frame::from_parts(img, 0, 0, Delay::from_millis(10));
                encoder.encode_frame(frame).unwrap();
            }
        }
        buf
    }

    fn solid_image(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_pixel(w, h, image::Rgba([100, 150, 200, 255]))
    }

    let limit = 256 * 1024;

    // Test 1: sequential processing — each frame released promptly
    {
        let gif_data = encode_gif(vec![
            solid_image(FRAME_W, FRAME_H),
            solid_image(FRAME_W, FRAME_H),
            solid_image(FRAME_W, FRAME_H),
        ]);

        let decoder = GifDecoder::new(Cursor::new(&gif_data)).unwrap();
        let mut reader = image::ImageReader::from_decoder(Box::new(decoder));
        let mut limits = Limits::no_limits();
        limits.max_alloc = Some(limit);
        reader.set_limits(limits).unwrap();

        let frames = reader.into_frames();
        let mut count = 0;
        for result in frames {
            let _frame = result.expect("each frame should decode within budget");
            count += 1;
        }
        assert_eq!(count, 3, "all three 96 KiB frames should decode sequentially");
    }

    // Test 2: oversized single frame rejected, budget not consumed
    {
        let gif_data = encode_gif(vec![
            solid_image(OVERSIZE_W, OVERSIZE_H),
            solid_image(FRAME_W, FRAME_H),
        ]);

        let decoder = GifDecoder::new(Cursor::new(&gif_data)).unwrap();
        let mut reader = image::ImageReader::from_decoder(Box::new(decoder));
        let mut limits = Limits::no_limits();
        limits.max_alloc = Some(limit);
        reader.set_limits(limits).unwrap();

        let mut frames = reader.into_frames();

        let err = frames.next().unwrap();
        match err {
            Err(image::ImageError::Limits(_)) => {}
            other => panic!("oversized frame should be rejected by limits, got {other:?}"),
        }
    }

    // Test 3: four normal frames, sequential release — budget only counts retained
    {
        let gif_data = encode_gif(vec![
            solid_image(FRAME_W, FRAME_H),
            solid_image(FRAME_W, FRAME_H),
            solid_image(FRAME_W, FRAME_H),
            solid_image(FRAME_W, FRAME_H),
        ]);

        let decoder = GifDecoder::new(Cursor::new(&gif_data)).unwrap();
        let mut reader = image::ImageReader::from_decoder(Box::new(decoder));
        let mut limits = Limits::no_limits();
        limits.max_alloc = Some(limit);
        reader.set_limits(limits).unwrap();

        let frames = reader.into_frames();
        let mut count = 0;
        for result in frames {
            let _frame = result.expect("four normal frames should decode sequentially");
            count += 1;
        }
        assert_eq!(count, 4, "four sequential 96 KiB frames should decode within 256 KiB");
    }

    // Test 4: holding multiple frames counts against budget
    {
        let gif_data = encode_gif(vec![
            solid_image(FRAME_W, FRAME_H),
            solid_image(FRAME_W, FRAME_H),
        ]);

        let decoder = GifDecoder::new(Cursor::new(&gif_data)).unwrap();
        let mut reader = image::ImageReader::from_decoder(Box::new(decoder));
        let mut limits = Limits::no_limits();
        limits.max_alloc = Some(limit);
        reader.set_limits(limits).unwrap();

        let mut frames = reader.into_frames();

        let frame1 = frames.next().unwrap().unwrap();
        // Second frame should fail because reader's half (128 KiB)
        // minus frame1's 96 KiB leaves only 32 KiB < 96 KiB needed.
        let result2 = frames.next().unwrap();
        assert!(
            result2.is_err(),
            "holding both 96 KiB frames should exceed reader's 128 KiB half-budget"
        );

        drop(frame1);
    }
}
