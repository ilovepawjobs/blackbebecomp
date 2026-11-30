
use bb_xmem::physical::{XMemAllocatePhysicalPages, XMemMapPhysicalPages};
use bb_xmem::{KB64, MEM_64K_PAGES, XMEM_CPU, XMEM_MAPPABLE, XMemVirtualAlloc};
use std::ffi::c_void;
use windows_sys::Win32::System::Memory::{MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery};

#[test]
#[ignore]
fn virtual_query_among_many_views() {
    const VIEWS: usize = 100_000;
    unsafe {
        let mut pages = [0usize; 64];
        let mut count = 64usize;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut count, pages.as_mut_ptr()), 1);
        let at = XMemVirtualAlloc(std::ptr::null_mut(), VIEWS * KB64, MEM_64K_PAGES | MEM_RESERVE, XMEM_CPU | XMEM_MAPPABLE, PAGE_READWRITE) as usize;
        assert!(at != 0);
        let t = std::time::Instant::now();
        for i in 0..VIEWS {
            let va = (at + i * KB64) as *mut c_void;
            assert_eq!(XMemMapPhysicalPages(va, 1, &pages[i % 64]), va);
        }
        println!("{VIEWS} single-page maps: {:.1} us each", t.elapsed().as_secs_f64() * 1e6 / VIEWS as f64);
        let query = |i: usize| {
            let mut m: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            VirtualQuery((at + i * KB64 + 4096) as *const c_void, &mut m, std::mem::size_of::<MEMORY_BASIC_INFORMATION>());
            m.RegionSize
        };
        let n = 20_000;
        let t = std::time::Instant::now();
        let mut sum = 0;
        for k in 0..n {
            sum += query((k * 7919) % VIEWS);
        }
        println!("VirtualQuery, quiet: {:.1} us each ({} bytes a region)", t.elapsed().as_secs_f64() * 1e6 / n as f64, sum / n);
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s2 = stop.clone();
        let base = at;
        let p = pages;
        let mapper = std::thread::spawn(move || {
            let mut maps = 0u64;
            while !s2.load(std::sync::atomic::Ordering::Relaxed) {
                for i in VIEWS - 1000..VIEWS {
                    let va = (base + i * KB64) as *mut c_void;
                    XMemMapPhysicalPages(va, 1, std::ptr::null());
                    XMemMapPhysicalPages(va, 1, &p[i % 64]);
                    maps += 2;
                }
            }
            maps
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        let t = std::time::Instant::now();
        for k in 0..n {
            sum += query((k * 7919) % (VIEWS - 1000));
        }
        let q = t.elapsed();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let maps = mapper.join().unwrap();
        println!("VirtualQuery while another thread maps and unmaps: {:.1} us each ({maps} map calls in all)", q.as_secs_f64() * 1e6 / n as f64);
        println!("change log entries now: {}", bb_xmem::CHANGE_SEQ.load(std::sync::atomic::Ordering::SeqCst));
    }
}

#[test]
#[ignore]
fn virtual_query_of_large_regions() {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, VirtualAlloc, VirtualFree};
    for (mb, touch) in [(64usize, false), (1024, false), (1024, true), (2048, true)] {
        unsafe {
            let bytes = mb << 20;
            let p = VirtualAlloc(std::ptr::null(), bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) as *mut u8;
            assert!(!p.is_null());
            if touch {
                for o in (0..bytes).step_by(4096) {
                    p.add(o).write(1);
                }
            }
            let n = 200;
            let t = std::time::Instant::now();
            let mut sum = 0;
            for k in 0..n {
                let mut m: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
                VirtualQuery(p.add((k * 4096 * 13) % bytes) as *const c_void, &mut m, std::mem::size_of::<MEMORY_BASIC_INFORMATION>());
                sum += m.RegionSize;
            }
            println!("{mb} MB committed{}: VirtualQuery {:.1} us each (region {} MB on average)", if touch { ", every page written" } else { "" }, t.elapsed().as_secs_f64() * 1e6 / n as f64, sum / n >> 20);
            VirtualFree(p as *mut c_void, 0, MEM_RELEASE);
        }
    }
}
