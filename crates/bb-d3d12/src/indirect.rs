use crate::draw::{DrawState, RootArg};
use crate::object::Header;
use crate::sched::Op;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;

pub static EXPANDED: AtomicU64 = AtomicU64::new(0);

struct Buffer {
    object: usize,
    offset: u64,
    size: u64,
}

unsafe impl Send for Buffer {}
unsafe impl Sync for Buffer {}

impl Buffer {
    unsafe fn capture(object: *mut Header, offset: u64, size: u64) -> Result<Self, String> {
        if object.is_null() || crate::object::kind_of(object).is_none_or(|k| k.name != "ID3D12Resource") {
            return Err("an indirect buffer is not a resource".into());
        }
        let s = unsafe { crate::resource::state(object) };
        if s.desc.dimension != 1 || offset % 4 != 0 || offset.checked_add(size).is_none_or(|end| end > s.desc.width) {
            return Err(format!("indirect buffer range {offset:#x} + {size:#x} exceeds {:#x} or is unaligned", s.desc.width));
        }
        let retain: unsafe extern "system" fn(*mut Header) -> u32 = unsafe { std::mem::transmute(*(*object).table.add(1)) };
        unsafe { retain(object) };
        Ok(Self { object: object as usize, offset, size })
    }

    fn read(&self, queue: &ID3D12CommandQueue, bytes: u64) -> Result<Vec<u8>, String> {
        if bytes > self.size {
            return Err("indirect read exceeds its captured range".into());
        }
        let object = self.object as *mut Header;
        let s = unsafe { crate::resource::state(object) };
        if crate::draw::gpu_written(object) {
            let resource = unsafe { crate::resource::pc_resource(object) }.ok_or("GPU indirect buffer has no host resource")?;
            return read_gpu(queue, &resource, self.offset, bytes);
        }
        let va = s.va.checked_add(self.offset).ok_or("indirect address overflow")?;
        if let Some((resource, offset)) = crate::resource::indirect_gpu_alias(va, bytes)? {
            return read_gpu(queue, &resource, offset, bytes);
        }
        let mut data = vec![0u8; bytes as usize];
        let mut done = 0;
        while done < bytes {
            let address = va.checked_add(done).ok_or("indirect address overflow")?;
            let n = (bytes - done).min(crate::gpupages::PAGE - address % crate::gpupages::PAGE);
            let cpu = crate::gpupages::translate(address).ok_or_else(|| format!("unmapped indirect data at {address:#x}"))?;
            unsafe { std::ptr::copy_nonoverlapping(cpu as *const u8, data.as_mut_ptr().add(done as usize), n as usize) };
            done += n;
        }
        Ok(data)
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        let object = self.object as *mut Header;
        let release: unsafe extern "system" fn(*mut Header) -> u32 = unsafe { std::mem::transmute(*(*object).table.add(2)) };
        unsafe { release(object) };
    }
}

#[derive(Clone, Debug)]
struct Layout {
    arguments: Vec<[u32; 4]>,
    stride: u32,
    compute: bool,
}

impl Layout {
    fn new(arguments: &[[u32; 4]], stride: u32) -> Result<Self, String> {
        if arguments.is_empty() || stride % 4 != 0 {
            return Err("empty or unaligned indirect signature".into());
        }
        let mut size = 0u32;
        let mut terminal = None;
        for (k, a) in arguments.iter().enumerate() {
            let bytes = match a[0] {
                0 => 16,
                1 => 20,
                2 | 10 | 105 => 12,
                104 => 16,
                3 if a[1] < 16 => 16,
                4 => 16,
                5 if a[1] < 64 && a[2].checked_add(a[3]).is_some_and(|n| n <= 64) => a[3] * 4,
                6..=8 | 102 if a[1] < 64 => 8,
                100 if a[1] <= 64 && a[1] % 4 == 0 => a[1],
                101 => 4,
                107 => 16,
                t => return Err(format!("indirect argument type {t} or its parameters are not supported")),
            };
            size = size.checked_add(bytes).ok_or("indirect signature size overflow")?;
            if matches!(a[0], 0..=2 | 10 | 104 | 105 | 107) {
                if terminal.is_some() || k + 1 != arguments.len() {
                    return Err("an indirect launch must be the last and only launch argument".into());
                }
                terminal = Some(matches!(a[0], 2 | 104 | 105));
            }
        }
        if size > stride {
            return Err(format!("indirect arguments occupy {size} bytes but stride is {stride}"));
        }
        Ok(Self { arguments: arguments.to_vec(), stride, compute: terminal.ok_or("indirect signature has no launch")? })
    }

    fn reset(&self, draw: &mut DrawState) {
        for a in &self.arguments {
            match a[0] {
                3 => draw.vertex_buffers[a[1] as usize] = (0, 0, 0),
                4 => draw.index_buffer = None,
                5..=8 | 102 => {
                    let root = if self.compute { &mut draw.compute_root } else { &mut draw.root };
                    if let Some(slot) = root.get_mut(a[1] as usize) {
                        if a[0] == 5 {
                            if let RootArg::Constants(values) = slot {
                                for n in a[2]..a[2] + a[3] {
                                    if let Some(v) = values.get_mut(n as usize) { *v = 0; }
                                }
                            }
                        } else {
                            *slot = RootArg::None;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn record(&self, list: *mut Header, data: &[u8], count: u32) -> Result<(), String> {
        for command in 0..count as usize {
            let mut cursor = command * self.stride as usize;
            for a in &self.arguments {
                let mut word = || {
                    let value = u32::from_le_bytes(data[cursor..cursor + 4].try_into().unwrap());
                    cursor += 4;
                    value
                };
                match a[0] {
                    0 => {
                        let (count, instances, start, first) = (word(), word(), word(), word());
                        crate::draw::draw(list, false, count, instances, start, 0, first);
                    }
                    1 => {
                        let (count, instances, start, base, first) = (word(), word(), word(), word(), word());
                        crate::draw::draw(list, true, count, instances, start, base as i32, first);
                    }
                    2 | 104 | 105 => {
                        let (x, y, z) = (word(), word(), word());
                        let flags = match a[0] { 104 => word(), 105 => a[1], _ => 0 };
                        crate::draw::dispatch_x(list, x, y, z, flags);
                    }
                    3 | 4 => {
                        let address = word() as u64 | (word() as u64) << 32;
                        let (size, extra) = (word(), word());
                        let mut r = unsafe { crate::list::state(list) }.rec.lock().unwrap();
                        if a[0] == 3 { r.draw.vertex_buffers[a[1] as usize] = (address, size, extra); }
                        else { r.draw.index_buffer = Some((address, size, extra)); }
                    }
                    5..=8 | 102 => {
                        let mut r = unsafe { crate::list::state(list) }.rec.lock().unwrap();
                        let root = if self.compute { &mut r.draw.compute_root } else { &mut r.draw.root };
                        root.resize(root.len().max(a[1] as usize + 1), RootArg::None);
                        let slot = &mut root[a[1] as usize];
                        if a[0] == 5 {
                            if !matches!(slot, RootArg::Constants(_)) { *slot = RootArg::Constants(Vec::new()); }
                            if let RootArg::Constants(values) = slot {
                                values.resize(values.len().max((a[2] + a[3]) as usize), 0);
                                for n in a[2]..a[2] + a[3] { values[n as usize] = word(); }
                            }
                        } else {
                            let address = word() as u64 | (word() as u64) << 32;
                            *slot = if a[0] == 102 { RootArg::Table(address) } else { RootArg::Address(address) };
                        }
                    }
                    10 => {
                        let (x, y, z) = (word(), word(), word());
                        if y != 1 || z != 1 {
                            static REPORTED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                            if REPORTED.fetch_add(1, Relaxed) < 8 {
                                let pso = unsafe { crate::list::state(list) }.rec.lock().unwrap().pso;
                                crate::warn(format_args!("indirect mesh record {command}, byte {:#x}, stride {}, type 10: raw [{x:#010x}, {y:#010x}, {z:#010x}], pipeline {pso:#x}", cursor - 12, self.stride));
                            }
                        }
                        crate::draw::dispatch_mesh(list, x, y, z, 0, 0);
                    }
                    100 => cursor += a[1] as usize,
                    101 => unsafe { crate::list::state(list) }.rec.lock().unwrap().draw.topology = word(),
                    107 => {
                        let (groups, reserved, high, low) = (word(), word(), word(), word());
                        if reserved != 0 || high & !15 != 0 {
                            return Err("reserved mesh indirect argument bits are nonzero".into());
                        }
                        let payload = ((high as u64) << 36) | ((low as u64) << 4);
                        if payload != 0 { return Err("indirect mesh payload translation is not supported".into()); }
                        crate::draw::dispatch_mesh(list, groups, 1, 1, 0, 0);
                    }
                    _ => unreachable!(),
                }
            }
        }
        Ok(())
    }
}

pub struct Call {
    layout: Layout,
    maximum: u32,
    args: Buffer,
    count: Option<Buffer>,
    desc: crate::list::ListDesc,
    pso: usize,
    draw: DrawState,
}

impl Call {
    pub unsafe fn capture(list: *mut Header, signature: *mut Header, maximum: u32, args: *mut Header, offset: u64, count: *mut Header, count_offset: u64) -> Result<Self, String> {
        if signature.is_null() || crate::object::kind_of(signature).is_none_or(|k| k.name != "ID3D12CommandSignature") || maximum > 65535 {
            return Err("invalid indirect signature or maximum command count".into());
        }
        let signature = unsafe { crate::signature::state(signature) };
        let layout = Layout::new(&signature.arguments, signature.byte_stride)?;
        if signature.root_signature.is_null() && layout.arguments.iter().any(|a| matches!(a[0], 5..=8 | 102)) {
            return Err("indirect root updates require a root signature".into());
        }
        let args = unsafe { Buffer::capture(args, offset, maximum as u64 * layout.stride as u64) }?;
        let count = if count.is_null() { None } else { Some(unsafe { Buffer::capture(count, count_offset, 4) }?) };
        let state = unsafe { crate::list::state(list) };
        let mut rec = state.rec.lock().unwrap();
        if rec.pso != 0 && unsafe { crate::pso::state(rec.pso as *const Header) }.compute != layout.compute {
            return Err(format!("indirect signature launch type {} is incompatible with bound pipeline {:#x}", layout.arguments.last().unwrap()[0], rec.pso));
        }
        let draw = rec.draw.clone();
        let root = if layout.compute { draw.compute_root_signature } else { draw.root_signature };
        if !signature.root_signature.is_null() && signature.root_signature as usize != root {
            return Err("indirect signature root signature differs from the bound root signature".into());
        }
        layout.reset(&mut rec.draw);
        Ok(Self { layout, maximum, args, count, desc: state.desc, pso: rec.pso, draw })
    }

    pub fn compute(&self) -> bool { self.layout.compute }

    pub fn execute(&self, queue: &ID3D12CommandQueue) -> Result<(), String> {
        let count = match &self.count {
            Some(b) => self.maximum.min(u32::from_le_bytes(b.read(queue, 4)?.try_into().unwrap())),
            None => self.maximum,
        };
        if count == 0 { return Ok(()); }
        let data = self.args.read(queue, count as u64 * self.layout.stride as u64)?;
        let mut result = Ok(());
        let (ops, _allocator) = crate::list::record_indirect(self.desc, self.pso, self.draw.clone(), |list| {
            result = self.layout.record(list, &data, count);
        })?;
        result?;
        for op in ops {
            match op {
                Op::Pc(piece) => submit(queue, &piece.list)?,
                Op::Refresh(items) => crate::draw::refresh(&items),
                Op::Retain(_) => {},
                _ => return Err("unexpected operation while expanding indirect commands".into()),
            }
        }
        EXPANDED.fetch_add(count as u64, Relaxed);
        Ok(())
    }
}

pub(crate) fn submit(queue: &ID3D12CommandQueue, list: &ID3D12GraphicsCommandList) -> Result<(), String> {
    use windows::core::Interface;
    let device = crate::device::device().ok_or("no device")?;
    let fence: ID3D12Fence = unsafe { crate::device::state(device).pc.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.map_err(|e| e.to_string())?;
    unsafe {
        queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
        queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).map_err(|e| e.to_string())?;
        if fence.GetCompletedValue() == u64::MAX { return Err("device removed during indirect execution".into()); }
    }
    Ok(())
}

pub(crate) fn read_gpu(queue: &ID3D12CommandQueue, source: &ID3D12Resource, offset: u64, bytes: u64) -> Result<Vec<u8>, String> {
    let device = crate::device::device().ok_or("no device")?;
    let dev = unsafe { &crate::device::state(device).pc };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: bytes.max(4), Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let mut buffer: Option<ID3D12Resource> = None;
    unsafe { dev.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut buffer) }.map_err(|e| e.to_string())?;
    let buffer = buffer.ok_or("no indirect readback buffer")?;
    let queue_desc = unsafe { queue.GetDesc() };
    let allocator: ID3D12CommandAllocator = unsafe { dev.CreateCommandAllocator(queue_desc.Type) }.map_err(|e| e.to_string())?;
    let list: ID3D12GraphicsCommandList = unsafe { dev.CreateCommandList(0, queue_desc.Type, &allocator, None) }.map_err(|e| e.to_string())?;
    unsafe {
        list.ResourceBarrier(&[crate::present::barrier(source, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.CopyBufferRegion(&buffer, 0, source, offset, bytes);
        list.ResourceBarrier(&[crate::present::barrier(source, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        list.Close().map_err(|e| e.to_string())?;
    }
    submit(queue, &list)?;
    let mut cpu = std::ptr::null_mut();
    unsafe { buffer.Map(0, None, Some(&mut cpu)) }.map_err(|e| e.to_string())?;
    if cpu.is_null() { return Err("indirect readback mapping is null".into()); }
    let data = unsafe { std::slice::from_raw_parts(cpu as *const u8, bytes as usize) }.to_vec();
    unsafe { buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
    Ok(data)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn reads_gpu_generated_arguments_at_the_requested_offset() {
        assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null_mut()) }, crate::S_OK);
        let device = crate::device::device().unwrap();
        let dev = unsafe { &crate::device::state(device).pc };
        let queue: ID3D12CommandQueue = unsafe { dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()) }.unwrap();
        let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 256, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
        let mut upload: Option<ID3D12Resource> = None;
        let mut source: Option<ID3D12Resource> = None;
        unsafe {
            dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut upload).unwrap();
            dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut source).unwrap();
        }
        let (upload, source) = (upload.unwrap(), source.unwrap());
        let words = [0xDEAD_BEEFu32, 17, 3, 5, 0xCAFE_BABE];
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut cpu = std::ptr::null_mut();
        unsafe {
            upload.Map(0, None, Some(&mut cpu)).unwrap();
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), cpu as *mut u8, bytes.len());
            upload.Unmap(0, None);
        }
        let allocator: ID3D12CommandAllocator = unsafe { dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }.unwrap();
        let list: ID3D12GraphicsCommandList = unsafe { dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None) }.unwrap();
        unsafe {
            list.CopyBufferRegion(&source, 0, &upload, 0, bytes.len() as u64);
            list.ResourceBarrier(&[crate::present::barrier(&source, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            list.Close().unwrap();
        }
        submit(&queue, &list).unwrap();
        assert_eq!(read_gpu(&queue, &source, 4, 12).unwrap(), bytes[4..16]);
        assert_eq!(read_gpu(&queue, &source, 8, 4).unwrap(), 3u32.to_le_bytes());
    }

    #[test]
    #[ignore]
    fn reads_gpu_written_alias_for_indirect_arguments_and_count() {
        use std::ffi::c_void;
        use windows_sys::Win32::System::Memory::{VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE};
        assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null_mut()) }, crate::S_OK);
        let device = crate::device::device().unwrap();
        let dev = unsafe { &crate::device::state(device).pc };
        let queue: ID3D12CommandQueue = unsafe { dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()) }.unwrap();
        let alloc = || {
            let addr = unsafe { VirtualAlloc(std::ptr::null_mut(), 65_536, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
            assert!(!addr.is_null());
            addr
        };
        let (src_va, dst_va) = (alloc(), alloc());
        let make = |va, flags| {
            let d = crate::resource::ResourceDesc { dimension: 1, width: 256, height: 1, depth_or_array_size: 1, mip_levels: 1, sample_count: 1, layout: 1, flags, ..Default::default() };
            let mut out = std::ptr::null_mut::<c_void>();
            assert_eq!(unsafe { crate::resource::create_placed_resource_x(device, va, &d, 0, std::ptr::null(), &crate::slots::IID_D3D12_RESOURCE, &mut out) }, crate::S_OK);
            out.cast::<Header>()
        };
        let source = make(src_va as u64, 0);
        let writer = make(dst_va as u64, 4);
        let logical = make(dst_va as u64 + 16, 0);
        let input = [3u32, 1, 1, 2];
        unsafe { std::ptr::copy_nonoverlapping(input.as_ptr(), src_va.cast::<u32>().add(2), input.len()) };
        let args = unsafe { Buffer::capture(logical, 16, 12) }.unwrap();
        let count = unsafe { Buffer::capture(logical, 28, 4) }.unwrap();
        let direct = unsafe { Buffer::capture(writer, 32, 12) }.unwrap();
        assert_eq!(args.read(&queue, 12).unwrap(), [0; 12]);
        assert_eq!(count.read(&queue, 4).unwrap(), [0; 4]);
        let desc = crate::list::ListDesc { list_type: 0, flags: 0, node_mask: 0, resource_barrier_batch_size: 0 };
        let (ops, _allocator) = crate::list::record_indirect(desc, 0, DrawState::default(), |list| {
            crate::draw::copy_buffer_region_gpu(list, writer, 32, source, 8, 16);
        }).unwrap();
        for op in ops {
            match op {
                Op::Pc(piece) => submit(&queue, &piece.list).unwrap(),
                Op::Refresh(items) => crate::draw::refresh(&items),
                Op::Retain(_) => {},
                _ => panic!("unexpected indirect alias producer operation"),
            }
        }
        assert!(crate::draw::gpu_written(writer));
        assert!(!crate::draw::gpu_written(logical));
        assert_eq!(unsafe { std::slice::from_raw_parts(dst_va.cast::<u8>().add(32), 16) }, &[0; 16]);
        let expected: Vec<_> = input[..3].iter().flat_map(|x| x.to_le_bytes()).collect();
        assert_eq!(args.read(&queue, 12).unwrap(), expected);
        assert_eq!(direct.read(&queue, 12).unwrap(), expected);
        assert_eq!(count.read(&queue, 4).unwrap(), 2u32.to_le_bytes());
        drop((args, count, direct));
        unsafe {
            for object in [logical, writer, source] { crate::object::unkeep(object); }
            VirtualFree(src_va, 0, MEM_RELEASE);
            VirtualFree(dst_va, 0, MEM_RELEASE);
        }
    }

    #[test]
    #[ignore]
    fn executes_translated_compute_with_indirect_roots_and_count() {
        use std::ffi::c_void;
        assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null_mut()) }, crate::S_OK);
        let device = crate::device::device().unwrap();
        let dev = unsafe { &crate::device::state(device).pc };
        let queue: ID3D12CommandQueue = unsafe { dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()) }.unwrap();
        let parameter = D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
            Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 } },
            ..Default::default()
        };
        let root_desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: 1, pParameters: &parameter, ..Default::default() };
        let mut blob = None;
        unsafe { D3D12SerializeRootSignature(&root_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None) }.unwrap();
        let blob = blob.unwrap();
        let mut root = std::ptr::null_mut::<c_void>();
        assert_eq!(unsafe { crate::rootsig::create_root_signature(device, 0, blob.GetBufferPointer().cast(), blob.GetBufferSize(), &crate::slots::IID_D3D12_ROOT_SIGNATURE, &mut root) }, crate::S_OK);
        let root = root.cast::<Header>();
        let code: Vec<u8> = [0x7E00_02FFu32, 0x1234_5678, 0xE070_0000, 0x8001_0000, 0xBF81_0000].into_iter().flat_map(u32::to_le_bytes).collect();
        let packet: Vec<u8> = [0u32, 0, 0, 0x10001, 1, 0, 8 << 1].into_iter().flat_map(u32::to_le_bytes).collect();
        let mut shaders = std::array::from_fn(|_| crate::pso::DeserializeShader { instructions: std::ptr::null(), instructions_size: 0, metadata: std::ptr::null(), metadata_size: 0 });
        shaders[0].instructions = code.as_ptr();
        shaders[0].instructions_size = code.len();
        let desc = crate::pso::DeserializeDesc { root_signature: root, packet: packet.as_ptr(), packet_size: packet.len(), metadata: std::ptr::null(), metadata_size: 0, shaders };
        let mut pso = std::ptr::null_mut::<c_void>();
        assert_eq!(unsafe { crate::pso::deserialize_compute_pipeline_state_x(device, &desc, &crate::slots::IID_D3D12_PIPELINE_STATE, &mut pso) }, crate::S_OK);
        let make_buffer = |flags| {
            use windows_sys::Win32::System::Memory::*;
            let address = unsafe { VirtualAlloc(std::ptr::null(), 65536, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
            assert_ne!(address, 0);
            let desc = crate::resource::ResourceDesc { dimension: 1, width: 65536, height: 1, depth_or_array_size: 1, mip_levels: 1, sample_count: 1, layout: 1, flags, ..Default::default() };
            let mut resource = std::ptr::null_mut::<c_void>();
            assert_eq!(unsafe { crate::resource::create_placed_resource_x(device, address, &desc, 0, std::ptr::null(), &crate::slots::IID_D3D12_RESOURCE, &mut resource) }, crate::S_OK);
            (resource.cast::<Header>(), address)
        };
        let (output, output_va) = make_buffer(4);
        let (arguments, arguments_va) = make_buffer(0);
        let (count, count_va) = make_buffer(4);
        let second = output_va + 4;
        let data = [0xDEAD_BEEF, output_va as u32, (output_va >> 32) as u32, 3, 1, 1, second as u32, (second >> 32) as u32, 1, 1, 1];
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), arguments_va as *mut u32, data.len());
            ((count_va + 8) as *mut u32).write(1);
        }
        let argument_descs = [[8, 0, 0, 0], [2, 0, 0, 0]];
        let signature_desc = crate::signature::SignatureDesc { byte_stride: 20, count: 2, arguments: argument_descs.as_ptr(), node_mask: 0 };
        let mut signature = std::ptr::null_mut::<c_void>();
        assert_eq!(unsafe { crate::signature::create_command_signature(device, &signature_desc, root, &crate::slots::IID_D3D12_COMMAND_SIGNATURE, &mut signature) }, crate::S_OK);
        let draw = DrawState { compute_root_signature: root as usize, ..Default::default() };
        let desc = crate::list::ListDesc { list_type: 0, flags: 0, node_mask: 0, resource_barrier_batch_size: 0 };
        let mut call = None;
        let _ = crate::list::record_indirect(desc, pso as usize, draw, |list| {
            call = Some(unsafe { Call::capture(list, signature.cast(), 2, arguments, 4, count, 8) }.unwrap());
        }).unwrap();
        let call = call.unwrap();
        call.execute(&queue).unwrap();
        let resource = unsafe { crate::resource::pc_resource(output) }.unwrap();
        let result = read_gpu(&queue, &resource, 0, 8).unwrap();
        assert_eq!(u32::from_le_bytes(result[..4].try_into().unwrap()), 0x1234_5678);
        assert_eq!(u32::from_le_bytes(result[4..8].try_into().unwrap()), 0);
        let producer = DrawState { compute_root_signature: root as usize, compute_root: vec![RootArg::Address(count_va + 8)], ..Default::default() };
        let (ops, _producer_allocator) = crate::list::record_indirect(desc, pso as usize, producer, |list| {
            crate::draw::dispatch(list, 1, 1, 1);
        }).unwrap();
        for op in ops {
            match op {
                Op::Pc(piece) => submit(&queue, &piece.list).unwrap(),
                Op::Refresh(items) => crate::draw::refresh(&items),
                Op::Retain(_) => {},
                _ => panic!("unexpected compute producer operation"),
            }
        }
        assert!(crate::draw::gpu_written(count));
        call.execute(&queue).unwrap();
        let result = read_gpu(&queue, &resource, 0, 8).unwrap();
        assert_eq!(u32::from_le_bytes(result[..4].try_into().unwrap()), 0x1234_5678);
        assert_eq!(u32::from_le_bytes(result[4..8].try_into().unwrap()), 0x1234_5678);

        let (first_write, first_va) = make_buffer(4);
        unsafe { (first_va as *mut u8).write_bytes(0xA5, 64) };
        let props = crate::device::HeapProperties { heap_type: 3, cpu_page_property: 0, memory_pool_preference: 0, creation_node_mask: 1, visible_node_mask: 1 };
        let buffer_desc = crate::resource::ResourceDesc { dimension: 1, width: 256, height: 1, depth_or_array_size: 1, mip_levels: 1, sample_count: 1, layout: 1, ..Default::default() };
        let mut readback = std::ptr::null_mut::<c_void>();
        assert_eq!(unsafe { crate::resource::create_committed_resource(device, &props, 0, &buffer_desc, 0x400, std::ptr::null(), &crate::slots::IID_D3D12_RESOURCE, &mut readback) }, crate::S_OK);
        let readback = readback.cast::<Header>();
        let cpu = unsafe { crate::resource::state(readback).va } as *mut u8;
        unsafe { cpu.write_bytes(0xB7, 256) };
        let draw = DrawState { compute_root_signature: root as usize, compute_root: vec![RootArg::Address(first_va + 4)], ..Default::default() };
        let (ops, owner) = crate::list::record_indirect(desc, pso as usize, draw, |list| {
            assert!(!crate::draw::gpu_written(first_write));
            crate::draw::dispatch(list, 1, 1, 1);
            assert!(crate::draw::gpu_written(first_write));
            let slot = crate::slots::D3D12_GRAPHICS_COMMAND_LIST8.iter().position(|s| *s == "CopyBufferRegion").unwrap();
            let copy: unsafe extern "system" fn(*mut Header, *mut Header, u64, *mut Header, u64, u64) = unsafe { std::mem::transmute(*(*list).table.add(slot)) };
            unsafe { copy(list, readback, 17, first_write, 0, 12) };
        }).unwrap();
        assert!(!ops.iter().any(|op| matches!(op, Op::Copy { .. })));
        assert_eq!(ops.iter().filter(|op| matches!(op, Op::GuestReadback(_))).count(), 1);
        let worker = crate::sched::start_on("compute-first-write-copy", queue, dev);
        let (unblock, gate) = std::sync::mpsc::channel();
        let (entered, waiting) = std::sync::mpsc::channel();
        worker.send(crate::sched::Work::Then(Box::new(move || {
            entered.send(()).unwrap();
            let _ = gate.recv_timeout(std::time::Duration::from_secs(10));
        })));
        waiting.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        worker.send(crate::sched::Work::Ops(ops));
        drop(owner);
        let (done, completion) = std::sync::mpsc::channel();
        worker.send(crate::sched::Work::Then(Box::new(move || done.send(()).unwrap())));
        assert!(matches!(completion.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
        assert_eq!(unsafe { std::slice::from_raw_parts(cpu, 256) }, &[0xB7; 256]);
        unblock.send(()).unwrap();
        completion.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert_eq!(unsafe { std::slice::from_raw_parts(first_va as *const u8, 64) }, &[0xA5; 64]);
        let mut expected = [0xB7u8; 256];
        expected[17..29].fill(0xA5);
        expected[21..25].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        assert_eq!(unsafe { std::slice::from_raw_parts(cpu, 256) }, &expected);
        crate::common::release(readback);
        crate::common::release(first_write);
        unsafe { windows_sys::Win32::System::Memory::VirtualFree(first_va as *mut c_void, 0, windows_sys::Win32::System::Memory::MEM_RELEASE); }
    }

    #[test]
    fn validates_console_argument_layouts() {
        for (kind, bytes, compute) in [(0, 16, false), (1, 20, false), (2, 12, true), (104, 16, true), (105, 12, true), (107, 16, false)] {
            let layout = Layout::new(&[[kind, 0, 0, 0]], bytes).unwrap();
            assert_eq!(layout.compute, compute);
            assert!(Layout::new(&[[kind, 0, 0, 0]], bytes - 4).is_err());
        }
        let arguments = [[100, 12, 0, 0], [3, 15, 0, 0], [5, 4, 2, 3], [102, 6, 0, 0], [1, 0, 0, 0]];
        assert!(Layout::new(&arguments, 68).is_ok());
        assert!(Layout::new(&arguments, 64).is_err());
        for arguments in [vec![], vec![[0, 0, 0, 0], [2, 0, 0, 0]], vec![[100, 65, 0, 0], [0, 0, 0, 0]], vec![[3, 16, 0, 0], [0, 0, 0, 0]], vec![[5, 0, u32::MAX, 1], [0, 0, 0, 0]], vec![[103, 0, 0, 0], [0, 0, 0, 0]]] {
            assert!(Layout::new(&arguments, 128).is_err());
        }
    }

    #[test]
    fn clears_only_indirect_state_after_execution() {
        let layout = Layout::new(&[[3, 2, 0, 0], [4, 0, 0, 0], [5, 0, 1, 2], [6, 1, 0, 0], [0, 0, 0, 0]], 64).unwrap();
        let mut state = DrawState::default();
        state.vertex_buffers[1] = (128, 64, 16);
        state.vertex_buffers[2] = (256, 64, 16);
        state.index_buffer = Some((512, 64, 42));
        state.root = vec![RootArg::Constants(vec![1, 2, 3, 4]), RootArg::Address(1024)];
        state.compute_root = vec![RootArg::Address(2048)];
        layout.reset(&mut state);
        assert_eq!(state.vertex_buffers[1], (128, 64, 16));
        assert_eq!(state.vertex_buffers[2], (0, 0, 0));
        assert!(state.index_buffer.is_none());
        assert!(matches!(&state.root[0], RootArg::Constants(v) if v == &[1, 0, 0, 4]));
        assert!(matches!(state.root[1], RootArg::None));
        assert!(matches!(state.compute_root[0], RootArg::Address(2048)));
    }
}
