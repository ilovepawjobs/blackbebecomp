
use bb_d3d12::resource::ResourceDesc;
use std::time::Instant;

fn plane(w: u64, h: u32, format: u32) {
    let desc = ResourceDesc { dimension: 3, alignment: 0, width: w, height: h, depth_or_array_size: 1, mip_levels: 1, format, sample_count: 1, sample_quality: 0, layout: 0, flags: 0 };
    let size = bb_d3d12::xg::layout(&desc).expect("XG layout").size as usize;
    let tiled: Vec<u8> = (0..size).map(|i| (i * 31 % 251) as u8).collect();
    let pitch = (w as u32).next_multiple_of(256);
    let mut linear = vec![0u8; pitch as usize * h as usize];
    let t = Instant::now();
    let c = bb_d3d12::xg::Computer::new(&desc).expect("XG computer");
    let made = t.elapsed();
    let mut runs = Vec::new();
    for _ in 0..5 {
        let t = Instant::now();
        let hr = unsafe { c.copy_from(linear.as_mut_ptr(), 0, tiled.as_ptr(), pitch, pitch * h) };
        assert_eq!(hr, 0);
        runs.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let t = Instant::now();
    let mut s = 0u64;
    for c in tiled.chunks(8) {
        s = s.wrapping_mul(31).wrapping_add(c[0] as u64);
    }
    println!("{w}x{h} format {format}: {size} bytes tiled; computer made in {:.2} ms; CopyFromSubresource {:?} ms; a plain pass over the bytes {:.2} ms ({s})", made.as_secs_f64() * 1000.0, runs.iter().map(|r| (r * 100.0).round() / 100.0).collect::<Vec<_>>(), t.elapsed().as_secs_f64() * 1000.0);
}

#[test]
#[ignore]
fn video_planes() {
    plane(3840, 2160, 61);
    plane(1920, 1080, 61);
}

#[test]
#[ignore]
fn run_plan() {
    for (w, h) in [(3840u64, 2160u32), (1920, 1080)] {
        let desc = ResourceDesc { dimension: 3, alignment: 0, width: w, height: h, depth_or_array_size: 1, mip_levels: 1, format: 61, sample_count: 1, sample_quality: 0, layout: 0, flags: 0 };
        let size = bb_d3d12::xg::layout(&desc).unwrap().size as usize;
        let tiled: Vec<u8> = (0..size).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let c = bb_d3d12::xg::Computer::new(&desc).unwrap();
        let t = Instant::now();
        let mut runs: Vec<(u32, u32, u64, u32)> = Vec::new();
        for y in 0..h {
            let mut x = 0u64;
            while x < w {
                let o = c.texel_offset(0, x, y, 0);
                let mut n = 1u64;
                while x + n < w && c.texel_offset(0, x + n, y, 0) == o + n {
                    n += 1;
                }
                runs.push((y, x as u32, o, n as u32));
                x += n;
            }
        }
        let built = t.elapsed().as_secs_f64() * 1000.0;
        let pitch = (w as usize).next_multiple_of(256);
        let mut reference = vec![0u8; pitch * h as usize];
        unsafe { c.copy_from(reference.as_mut_ptr(), 0, tiled.as_ptr(), pitch as u32, (pitch * h as usize) as u32) };
        let mut out = vec![0u8; pitch * h as usize];
        let t = Instant::now();
        for &(y, x, o, n) in &runs {
            let d = y as usize * pitch + x as usize;
            out[d..d + n as usize].copy_from_slice(&tiled[o as usize..o as usize + n as usize]);
        }
        let one = t.elapsed().as_secs_f64() * 1000.0;
        let mut out8 = vec![0u8; pitch * h as usize];
        let t = Instant::now();
        {
            let chunk = runs.len().div_ceil(8);
            let base = out8.as_mut_ptr() as usize;
            std::thread::scope(|s| {
                for part in runs.chunks(chunk) {
                    let tiled = &tiled;
                    s.spawn(move || {
                        for &(y, x, o, n) in part {
                            let d = y as usize * pitch + x as usize;
                            unsafe { std::ptr::copy_nonoverlapping(tiled.as_ptr().add(o as usize), (base + d) as *mut u8, n as usize) };
                        }
                    });
                }
            });
        }
        let eight = t.elapsed().as_secs_f64() * 1000.0;
        let lens: Vec<u32> = runs.iter().map(|r| r.3).collect();
        println!("{w}x{h}: plan built in {built:.0} ms, {} runs (min {} max {} bytes); copy 1 thread {one:.2} ms, 8 threads {eight:.2} ms; equal to XG: {} / {}", runs.len(), lens.iter().min().unwrap(), lens.iter().max().unwrap(), out == reference, out8 == reference);
    }
}

#[test]
#[ignore]
fn block_pattern() {
    for &(w, h, f, bpe, bw, bh) in &[(3840u64, 2160u32, 61u32, 1u64, 256u64, 256u32), (2048, 2048, 98, 16, 64, 64), (1024, 1024, 71, 8, 128, 64), (1024, 1024, 28, 4, 128, 128), (512, 512, 10, 8, 128, 64)] {
        let block = f == 98 || f == 71;
        let desc = ResourceDesc { dimension: 3, alignment: 0, width: w, height: h, depth_or_array_size: 1, mip_levels: 1, format: f, sample_count: 1, sample_quality: 0, layout: 0, flags: 0 };
        let c = bb_d3d12::xg::Computer::new(&desc).unwrap();
        let (ew, eh) = if block { (w / 4, h / 4) } else { (w, h) };
        let first: Vec<u64> = (0..bh).flat_map(|y| (0..bw).map(move |x| (x, y))).map(|(x, y)| c.texel_offset(0, x.min(ew - 1), y.min(eh - 1), 0)).collect();
        let base0 = first[0];
        let (mut add_ok, mut xor_ok, mut blocks) = (true, true, 0);
        for by in 0..eh.div_ceil(bh) {
            for bx in 0..ew.div_ceil(bw) {
                let (x0, y0) = (bx * bw, by * bh);
                if x0 + bw > ew || y0 + bh > eh {
                    continue;
                }
                blocks += 1;
                let base = c.texel_offset(0, x0, y0, 0);
                for y in 0..bh {
                    for x in 0..bw {
                        let o = c.texel_offset(0, x0 + x, y0 + y, 0);
                        let p = first[(y as u64 * bw + x) as usize];
                        if o.wrapping_sub(base) != p - base0 { add_ok = false; }
                        if o ^ base != p ^ base0 { xor_ok = false; }
                    }
                }
            }
        }
        println!("{w}x{h} format {f} ({bpe} B/element, block {bw}x{bh} elements): {blocks} whole blocks; one pattern + block base: {add_ok}; one pattern XOR block base: {xor_ok}");
    }
}

#[test]
#[ignore]
fn swizzle_blocks() {
    for &(w, h, f, mips) in &[(3840u64, 2160u32, 61u32, 1u16), (2048, 2048, 98, 12), (1024, 1024, 71, 11), (1024, 1024, 28, 1), (512, 512, 10, 1), (256, 256, 28, 1), (64, 64, 98, 1), (1920, 1080, 87, 1)] {
        let desc = ResourceDesc { dimension: 3, alignment: 0, width: w, height: h, depth_or_array_size: 1, mip_levels: mips, format: f, sample_count: 1, sample_quality: 0, layout: 0, flags: 0 };
        let c = bb_d3d12::xg::Computer::new(&desc).unwrap();
        println!("{w}x{h} format {f} mips {mips}: block {:?}", c.swizzle_block(0));
    }
}
