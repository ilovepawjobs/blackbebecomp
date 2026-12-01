use super::*;
use std::cell::RefCell;

static BUDGET: crate::compute_warm::Budget = crate::compute_warm::Budget::new(1024, 128 << 20);

thread_local! {
    static CAPTURE: RefCell<Option<Frame>> = const { RefCell::new(None) };
}

enum View {
    Srv(Option<ID3D12Resource>, D3D12_SHADER_RESOURCE_VIEW_DESC),
    Uav(Option<ID3D12Resource>, D3D12_UNORDERED_ACCESS_VIEW_DESC),
}

struct Frame {
    views: HashMap<u32, View>,
    resources: Vec<ID3D12Resource>,
    permits: Vec<crate::compute_warm::Reservation<'static>>,
    valid: bool,
}

pub struct ComputeBindings {
    pub(crate) views: Option<ID3D12DescriptorHeap>,
    pub(crate) constants: Option<ID3D12Resource>,
    resources: Vec<ID3D12Resource>,
    guest_pipelines: Mutex<Vec<usize>>,
    _permits: Vec<crate::compute_warm::Reservation<'static>>,
}

unsafe impl Send for ComputeBindings {}
unsafe impl Sync for ComputeBindings {}

impl ComputeBindings {
    pub(crate) fn hold_pipeline(&self, source: usize) {
        let mut pipelines = self.guest_pipelines.lock().unwrap();
        if !pipelines.contains(&source) {
            unsafe { crate::object::keep(source as *mut Header) };
            pipelines.push(source);
        }
    }
}

impl Drop for ComputeBindings {
    fn drop(&mut self) {
        for source in self.guest_pipelines.get_mut().unwrap().drain(..) {
            unsafe { crate::object::unkeep(source as *mut Header) };
        }
    }
}

pub(crate) struct Capture<'a> {
    list: &'a crate::list::State,
    count: usize,
}

pub(super) fn eligible(t: &Translation) -> bool {
    !t.dynamic() && t.resources.iter().all(|r| matches!(r,
        Resource::VertexBuffer { .. } | Resource::RootBuffer { .. } | Resource::RootRwBuffer { .. }
        | Resource::TableBuffer { index: None, .. } | Resource::TableTyped { index: None, .. }
        | Resource::TableRwBuffer { index: None, .. } | Resource::TableRwTyped { index: None, .. }
    ))
}

impl<'a> Capture<'a> {
    pub(crate) fn start(list: &'a crate::list::State, t: &Translation) -> Option<Self> {
        if !eligible(t) {
            return None;
        }
        CAPTURE.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.is_some() {
                return None;
            }
            let permit = BUDGET.reserve(0)?;
            *slot = Some(Frame { views: HashMap::new(), resources: Vec::new(), permits: vec![permit], valid: true });
            Some(Self { list, count: t.resources.len() })
        })
    }

    pub(crate) fn finish(self, words: &mut [u32]) -> Result<Arc<ComputeBindings>, String> {
        let device = crate::device::device().ok_or("no device for retained compute bindings")?;
        let dev = unsafe { &crate::device::state(device).pc };
        let pc = pc().ok_or("no PC heaps for retained compute bindings")?;
        let descriptors = u32::try_from(self.count).ok().and_then(|n| n.checked_add(16)).ok_or("retained descriptor count overflow")?;
        let constants_bytes = (words.len() as u64).checked_mul(4).and_then(|n| n.checked_next_multiple_of(256)).filter(|n| *n > 0).ok_or("retained constants size overflow")?;
        CAPTURE.with(|slot| {
            let mut slot = slot.borrow_mut();
            let frame = slot.as_mut().ok_or("no compute bindings capture")?;
            if !frame.valid || words.len() < self.count || words[..self.count].iter().any(|i| !frame.views.contains_key(i)) {
                return Err("compute bindings cannot be retained completely".into());
            }
            let heap_bytes = u64::from(descriptors) * u64::from(pc.view_size);
            let permit = BUDGET.reserve(usize::try_from(heap_bytes + constants_bytes).map_err(|_| "retained binding size overflow")?).ok_or("retained compute binding budget exhausted")?;
            let heap: ID3D12DescriptorHeap = unsafe { dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: descriptors, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, ..Default::default() }) }.map_err(|e| format!("retained compute descriptor heap: {e}"))?;
            let start = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
            let handle = |index: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + (index * pc.view_size) as usize };
            let diagnostic = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { NumElements: 64, Flags: D3D12_BUFFER_UAV_FLAG_RAW, ..Default::default() } },
            };
            unsafe { dev.CreateUnorderedAccessView(&pc.diag, None, Some(&diagnostic), handle(15)) };
            for (k, index) in words.iter().take(self.count).enumerate() {
                let target = handle(k as u32 + 16);
                match &frame.views[index] {
                    View::Srv(resource, desc) => unsafe { dev.CreateShaderResourceView(resource.as_ref(), Some(desc), target) },
                    View::Uav(resource, desc) => unsafe { dev.CreateUnorderedAccessView(resource.as_ref(), None, Some(desc), target) },
                }
            }
            let (constants, cpu) = texture_upload_plane(dev, constants_bytes).ok_or("cannot allocate retained compute constants")?;
            for (k, index) in words.iter_mut().take(self.count).enumerate() {
                *index = k as u32 + 16;
            }
            unsafe {
                std::ptr::write_bytes(cpu, 0, constants_bytes as usize);
                std::ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), cpu, words.len() * 4);
            }
            let mut frame = slot.take().unwrap();
            frame.permits.push(permit);
            let bindings = Arc::new(ComputeBindings { views: Some(heap), constants: Some(constants), resources: frame.resources, guest_pipelines: Mutex::new(Vec::new()), _permits: frame.permits });
            crate::list::retain_compute(self.list, bindings.clone());
            Ok(bindings)
        })
    }
}

impl Drop for Capture<'_> {
    fn drop(&mut self) {
        if let Some(frame) = CAPTURE.with(|slot| slot.borrow_mut().take()) {
            if !frame.resources.is_empty() {
                crate::list::retain_compute(self.list, Arc::new(ComputeBindings { views: None, constants: None, resources: frame.resources, guest_pipelines: Mutex::new(Vec::new()), _permits: frame.permits }));
            }
        }
    }
}

pub(crate) fn upload(va: u64, bytes: u64) -> Option<(ID3D12Resource, usize)> {
    CAPTURE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let frame = slot.as_mut().filter(|frame| frame.valid)?;
        let Some(length) = bytes.checked_next_multiple_of(256).filter(|n| *n > 0 && *n <= isize::MAX as u64) else { frame.valid = false; return None };
        let Some(permit) = usize::try_from(length).ok().and_then(|n| BUDGET.reserve(n)) else { frame.valid = false; return None };
        let Some(device) = crate::device::device() else { frame.valid = false; return None };
        let Some((resource, cpu)) = texture_upload_plane(unsafe { &crate::device::state(device).pc }, length) else { frame.valid = false; return None };
        unsafe { std::ptr::write_bytes(cpu, 0, length as usize) };
        let mut done = 0;
        while done < bytes {
            let Some(source) = va.checked_add(done) else { frame.valid = false; return None };
            let n = (crate::gpupages::PAGE - source % crate::gpupages::PAGE).min(bytes - done);
            if source >= crate::gpupages::PAGE {
                if let Some(address) = crate::gpupages::translate(source).filter(|&address| crate::gpupages::readable_until(address, n) >= address.saturating_add(n)) {
                    unsafe { std::ptr::copy_nonoverlapping(address as *const u8, cpu.add(done as usize), n as usize) };
                }
            }
            done += n;
        }
        frame.permits.push(permit);
        frame.resources.push(resource.clone());
        Some((resource, cpu as usize))
    })
}

pub(crate) fn srv(index: u32, resource: Option<&ID3D12Resource>, desc: D3D12_SHADER_RESOURCE_VIEW_DESC) {
    CAPTURE.with(|slot| {
        if let Some(frame) = slot.borrow_mut().as_mut() {
            if let Some(resource) = resource { frame.resources.push(resource.clone()); }
            frame.views.insert(index, View::Srv(resource.cloned(), desc));
        }
    });
}

pub(crate) fn uav(index: u32, resource: Option<&ID3D12Resource>, desc: D3D12_UNORDERED_ACCESS_VIEW_DESC) {
    CAPTURE.with(|slot| {
        if let Some(frame) = slot.borrow_mut().as_mut() {
            if let Some(resource) = resource { frame.resources.push(resource.clone()); }
            frame.views.insert(index, View::Uav(resource.cloned(), desc));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn captured_buffers_refresh_and_survive_descriptor_reuse() {
        assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }, crate::S_OK);
        let device = crate::device::device().unwrap();
        let dev = unsafe { &crate::device::state(device).pc };
        let buffer = |kind, state, flags| {
            let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 256, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: flags, ..Default::default() };
            let mut resource: Option<ID3D12Resource> = None;
            unsafe { dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut resource) }.unwrap();
            resource.unwrap()
        };
        let output = buffer(D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let readback = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE);
        let hlsl = "cbuffer C : register(b0, space99) { uint4 bindings; }; [numthreads(1,1,1)] void main() { ByteAddressBuffer a = ResourceDescriptorHeap[bindings.x]; RWByteAddressBuffer b = ResourceDescriptorHeap[bindings.y]; b.Store(0u, a.Load(0u) + bindings.z); }";
        let program = ComputeProgram { dxil: crate::dxc::compile(hlsl, "cs_6_6").unwrap(), source: None, phase: "native", native: Mutex::new(ComputeNative::Idle), continuations: Mutex::new(Vec::new()) };
        let native = program.create().unwrap();
        let code = bb_shader::decode::decode(&0xBF810000u32.to_le_bytes()).unwrap();
        let mut translation = translate::translate_compute(&code, 0, [1, 1, 1]).unwrap();
        translation.resources = vec![Resource::RootBuffer { user: 0 }, Resource::RootRwBuffer { user: 2 }];
        let mut input = Box::new([0u32; 64]);
        input[0] = 11;
        let pc = pc().unwrap();
        let mut owner = None;
        let mut source_index = 0;
        let desc = crate::list::ListDesc { list_type: 0, flags: 0, node_mask: 0, resource_barrier_batch_size: 0 };
        let (ops, _) = crate::list::record_indirect(desc, 0, DrawState::default(), |list| {
            let state = unsafe { crate::list::state(list) };
            let capture = Capture::start(state, &translation).unwrap();
            let (src, _) = pc.buffer_read(state, input.as_ptr() as u64, 16).unwrap();
            source_index = src;
            let (dst, _) = pc.raw_view_of(&output, 0, 16, true).unwrap();
            let mut words = [src, dst, 9, 0];
            let bindings = capture.finish(&mut words).unwrap();
            assert_eq!(words, [16, 17, 9, 0]);
            owner = Some(Arc::downgrade(&bindings));
            words[2] = 900;
            crate::list::record_pipeline(state, &native, |command| unsafe {
                command.SetDescriptorHeaps(&[Some(bindings.views.as_ref().unwrap().clone())]);
                command.SetComputeRootSignature(compute_root().unwrap());
                command.SetComputeRootConstantBufferView(0, bindings.constants.as_ref().unwrap().GetGPUVirtualAddress());
                command.SetPipelineState(&native);
                command.Dispatch(1, 1, 1);
                command.ResourceBarrier(&[crate::present::barrier(&output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                command.CopyBufferRegion(&readback, 0, &output, 0, 4);
            }).unwrap();
        }).unwrap();
        input[0] = 77;
        let null = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_SRV_DIMENSION_BUFFER, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { NumElements: 4, Flags: D3D12_BUFFER_SRV_FLAG_RAW, ..Default::default() } } };
        unsafe { dev.CreateShaderResourceView(None, Some(&null), pc.view_handle(source_index)) };
        assert!(owner.as_ref().unwrap().upgrade().is_some());
        drop((native, program));
        let queue: ID3D12CommandQueue = unsafe { dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()) }.unwrap();
        let worker = crate::sched::start_on("captured-bindings", queue, dev);
        worker.send(crate::sched::Work::Ops(ops));
        let (done, completion) = std::sync::mpsc::channel();
        worker.send(crate::sched::Work::Then(Box::new(move || { done.send(()).unwrap(); })));
        completion.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        assert!(owner.unwrap().upgrade().is_none());
        let mut cpu = std::ptr::null_mut();
        unsafe {
            readback.Map(0, None, Some(&mut cpu)).unwrap();
            assert_eq!(cpu.cast::<u32>().read(), if std::env::var_os("BLACKBEBE_REFRESH").is_some() { 86 } else { 20 });
            readback.Unmap(0, None);
        }
    }
}
