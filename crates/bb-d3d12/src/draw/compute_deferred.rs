use super::*;

struct GuestPipeline(usize);

impl Drop for GuestPipeline {
    fn drop(&mut self) {
        unsafe { crate::object::unkeep(self.0 as *mut Header) };
    }
}

pub(super) struct Recording {
    list: ID3D12GraphicsCommandList,
    allocator: ID3D12CommandAllocator,
    root: ID3D12RootSignature,
    source: GuestPipeline,
}

struct Completion(Arc<crate::sched::DeferredPiece>);

impl Drop for Completion {
    fn drop(&mut self) {
        self.0.publish(Err("deferred compute recording ended without a result".into()));
    }
}

impl Recording {
    pub(super) fn new(list_type: u32, pso: usize) -> Result<Self, String> {
        let device = crate::device::device().ok_or("no device for deferred compute")?;
        let dev = unsafe { &crate::device::state(device).pc };
        let root = compute_root().ok_or("no compute root signature")?.clone();
        let ty = crate::queue::pc_type(list_type);
        let allocator = unsafe { dev.CreateCommandAllocator(ty) }.map_err(|e| format!("deferred compute allocator: {e}"))?;
        let list = unsafe { dev.CreateCommandList(0, ty, &allocator, None) }.map_err(|e| format!("deferred compute command list: {e}"))?;
        crate::sched::piece_start(&list);
        if crate::diagnose::dred_on() {
            let n = crate::diagnose::new_piece(list.as_raw() as usize);
            let _ = unsafe { list.SetName(&windows::core::HSTRING::from(format!("bb-compute-piece-{n}"))) };
        }
        unsafe { crate::object::keep(pso as *mut Header) };
        Ok(Self { list, allocator, root, source: GuestPipeline(pso) })
    }

    pub(super) fn enqueue(self, state: &crate::list::State, program: &Arc<ComputeProgram>, bindings: Arc<ComputeBindings>, uavs: Vec<ID3D12Resource>, groups: [u32; 3], notes: String) -> Result<(), String> {
        let promise = Arc::new(crate::sched::DeferredPiece::default());
        crate::list::insert_compute(state, promise.clone())?;
        let trace = PipelineTrace::start(self.source.0, "compute", "recording", "queue");
        let completion = Completion(promise);
        let pso = self.source.0;
        ComputeProgram::record(pso, program, Box::new(move |native| {
            let trace = trace.begin();
            let result = self.finish(native, bindings, uavs, groups, notes);
            trace.end(&result);
            completion.0.publish(result);
        }));
        COMPUTE_DEFERRED.fetch_add(1, Relaxed);
        Ok(())
    }

    fn finish(self, native: Result<ID3D12PipelineState, String>, bindings: Arc<ComputeBindings>, uavs: Vec<ID3D12Resource>, groups: [u32; 3], notes: String) -> Result<Arc<crate::sched::PcPiece>, String> {
        let native = native?;
        let heap = bindings.views.as_ref().ok_or("deferred compute has no retained descriptor heap")?;
        let constants = bindings.constants.as_ref().ok_or("deferred compute has no retained constants")?;
        bindings.hold_pipeline(self.source.0);
        unsafe {
            self.list.SetDescriptorHeaps(&[Some(heap.clone())]);
            self.list.SetComputeRootSignature(&self.root);
            self.list.SetPipelineState(&native);
            self.list.SetComputeRootConstantBufferView(0, constants.GetGPUVirtualAddress());
            let before: Vec<_> = uavs.iter().map(|r| crate::present::barrier(r, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)).collect();
            let after: Vec<_> = uavs.iter().map(|r| crate::present::barrier(r, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)).collect();
            if !before.is_empty() { self.list.ResourceBarrier(&before); }
            self.list.Dispatch(groups[0], groups[1], groups[2]);
            crate::diagnose::piece_record(self.list.as_raw() as usize, true, self.source.0, notes);
            crate::sched::piece_last_groups(self.list.as_raw() as usize, groups[0], groups[1], groups[2]);
            if !after.is_empty() { self.list.ResourceBarrier(&after); }
        }
        crate::list::close_piece(&self.list).map_err(|e| format!("closing deferred compute recording: {e}"))?;
        Ok(Arc::new(crate::sched::PcPiece { list: self.list, _allocator: self.allocator, pipelines: vec![native], bindings: vec![bindings] }))
    }
}
