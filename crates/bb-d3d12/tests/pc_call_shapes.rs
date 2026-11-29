use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

const SHAPES: &[(&str, bool)] = &[
    ("srv_raw_in_range", true),
    ("uav_raw_in_range", true),
    ("null_srv_raw", true),
    ("null_uav_raw", true),
    ("null_srv_texture_dims", true),
    ("null_uav_texture_dims", true),
    ("srv_remade_2d_array", true),
    ("srv_raw_past_end", false),
    ("srv_raw_first_past_end", false),
    ("uav_raw_past_end", false),
    ("uav_raw_first_past_end", false),
    ("uav_raw_no_uav_flag", false),
    ("srv_raw_zero_elements", false),
    ("srv_buffer_xbox_strided_flag", false),
    ("srv_buffer_typeless_not_raw", false),
    ("srv_buffer_typed_past_end", false),
    ("srv_cube_of_one_slice", false),
    ("srv_mapping_zero", false),
    ("uav_buffer_xbox_strided_flag", false),
    ("copy_buffer_in_range", true),
    ("barrier_uav_pair", true),
    ("dispatch_in_range", true),
    ("copy_buffer_past_end", false),
    ("copy_buffer_zero_bytes", false),
    ("copy_texture_past_end", false),
    ("copy_buffer_same_resource", false),
    ("barrier_duplicate", false),
    ("barrier_upload_heap", false),
    ("viewports_17", false),
    ("viewport_nan", false),
    ("scissors_17", false),
    ("index_buffer_format_0", false),
    ("index_buffer_null", false),
    ("topology_undefined", false),
    ("topology_out_of_range", false),
    ("om_unwritten_rtv", false),
    ("dispatch_70000_groups", false),
    ("dispatch_zero_groups", false),
];

struct Rig {
    dev: ID3D12Device,
    queue: ID3D12CommandQueue,
    _alloc: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    heap: ID3D12DescriptorHeap,
}

unsafe fn buffer(dev: &ID3D12Device, width: u64, flags: D3D12_RESOURCE_FLAGS, heap: D3D12_HEAP_TYPE) -> ID3D12Resource {
    let h = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: width, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: flags, ..Default::default() };
    let state = if heap == D3D12_HEAP_TYPE_UPLOAD { D3D12_RESOURCE_STATE_GENERIC_READ } else { D3D12_RESOURCE_STATE_COMMON };
    let mut r: Option<ID3D12Resource> = None;
    unsafe { dev.CreateCommittedResource(&h, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r) }.expect("buffer");
    r.unwrap()
}

unsafe fn texture(dev: &ID3D12Device, slices: u16) -> ID3D12Resource {
    let h = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: 64, Height: 64, DepthOrArraySize: slices, MipLevels: 1, Format: DXGI_FORMAT_R8G8B8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default() };
    let mut r: Option<ID3D12Resource> = None;
    unsafe { dev.CreateCommittedResource(&h, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r) }.expect("texture");
    r.unwrap()
}

fn raw_srv(first: u64, n: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: first, NumElements: n, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } },
    }
}

fn raw_uav(first: u64, n: u32) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: first, NumElements: n, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW } },
    }
}

fn transition(r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER { pResource: std::mem::ManuallyDrop::new(Some(r.clone())), Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, StateBefore: before, StateAfter: after }),
        },
    }
}

unsafe fn compute_ready(rig: &Rig) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
    let dxil = bb_d3d12::dxc::compile("cbuffer c : register(b0, space99) { uint4 k; }\n[numthreads(1, 1, 1)] void main(uint3 t : SV_DispatchThreadID) { RWByteAddressBuffer o = ResourceDescriptorHeap[k.x]; o.Store(0, t.x); }\n", "cs_6_6")?;
    let params = [D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV, Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: 0, RegisterSpace: 99, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL }];
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 1, pParameters: params.as_ptr(), NumStaticSamplers: 0, pStaticSamplers: std::ptr::null(), Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED } },
    };
    unsafe {
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).map_err(|e| e.to_string())?;
        let blob = blob.unwrap();
        let root: ID3D12RootSignature = rig.dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).map_err(|e| e.to_string())?;
        let pd = D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())), CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr() as *const _, BytecodeLength: dxil.len() }, ..Default::default() };
        let pso: windows::core::Result<ID3D12PipelineState> = rig.dev.CreateComputePipelineState(&pd);
        drop(std::mem::ManuallyDrop::into_inner(pd.pRootSignature));
        let pso = pso.map_err(|e| e.to_string())?;
        let c = buffer(&rig.dev, 256, D3D12_RESOURCE_FLAG_NONE, D3D12_HEAP_TYPE_UPLOAD);
        let mut p = std::ptr::null_mut();
        c.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
        (p as *mut u32).write(1);
        let out = buffer(&rig.dev, 64, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_HEAP_TYPE_DEFAULT);
        let h = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rig.heap.GetCPUDescriptorHandleForHeapStart().ptr + rig.dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize };
        rig.dev.CreateUnorderedAccessView(&out, None, Some(&raw_uav(0, 16)), h);
        let samplers: ID3D12DescriptorHeap = rig.dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, NumDescriptors: 4, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 }).map_err(|e| e.to_string())?;
        rig.list.SetDescriptorHeaps(&[Some(rig.heap.clone()), Some(samplers.clone())]);
        std::mem::forget(samplers);
        rig.list.SetComputeRootSignature(&root);
        rig.list.SetPipelineState(&pso);
        rig.list.SetComputeRootConstantBufferView(0, c.GetGPUVirtualAddress());
        rig.list.ResourceBarrier(&[transition(&out, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        std::mem::forget((c, out));
        Ok((root, pso))
    }
}

unsafe fn make(rig: &Rig, shape: &str) -> Result<(), String> {
    let dev = &rig.dev;
    let l = &rig.list;
    let slot = unsafe { rig.heap.GetCPUDescriptorHandleForHeapStart() };
    let none = D3D12_RESOURCE_FLAG_NONE;
    let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    let def = D3D12_HEAP_TYPE_DEFAULT;
    unsafe {
        match shape {
            "srv_raw_in_range" => dev.CreateShaderResourceView(&buffer(dev, 1001, none, def), Some(&raw_srv(4, 246)), slot),
            "uav_raw_in_range" => dev.CreateUnorderedAccessView(&buffer(dev, 1001, uav, def), None, Some(&raw_uav(4, 246)), slot),
            "null_srv_raw" => dev.CreateShaderResourceView(None, Some(&raw_srv(0, 1)), slot),
            "null_uav_raw" => dev.CreateUnorderedAccessView(None, None, Some(&raw_uav(0, 1)), slot),
            "null_srv_texture_dims" => {
                for dim in [2, 3, 4, 5, 8, 9] {
                    let d = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT_R8G8B8A8_UNORM, ViewDimension: D3D12_SRV_DIMENSION(dim), Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, ..Default::default() };
                    dev.CreateShaderResourceView(None, Some(&d), slot);
                }
            }
            "null_uav_texture_dims" => {
                for dim in [2, 3, 4, 5, 8] {
                    let d = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT_R8G8B8A8_UNORM, ViewDimension: D3D12_UAV_DIMENSION(dim), ..Default::default() };
                    dev.CreateUnorderedAccessView(None, None, Some(&d), slot);
                }
            }
            "srv_remade_2d_array" => {
                let d = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2DArray: D3D12_TEX2D_ARRAY_SRV { MostDetailedMip: 0, MipLevels: 1, FirstArraySlice: 0, ArraySize: 1, PlaneSlice: 0, ResourceMinLODClamp: 0.0 } },
                };
                dev.CreateShaderResourceView(&texture(dev, 1), Some(&d), slot);
            }
            "srv_raw_past_end" => dev.CreateShaderResourceView(&buffer(dev, 1001, none, def), Some(&raw_srv(0, 251)), slot),
            "srv_raw_first_past_end" => dev.CreateShaderResourceView(&buffer(dev, 1000, none, def), Some(&raw_srv(400, 16)), slot),
            "uav_raw_past_end" => dev.CreateUnorderedAccessView(&buffer(dev, 1001, uav, def), None, Some(&raw_uav(0, 251)), slot),
            "uav_raw_first_past_end" => dev.CreateUnorderedAccessView(&buffer(dev, 1000, uav, def), None, Some(&raw_uav(400, 16)), slot),
            "uav_raw_no_uav_flag" => dev.CreateUnorderedAccessView(&buffer(dev, 1000, none, def), None, Some(&raw_uav(0, 16)), slot),
            "srv_raw_zero_elements" => dev.CreateShaderResourceView(&buffer(dev, 1000, none, def), Some(&raw_srv(0, 0)), slot),
            "srv_buffer_xbox_strided_flag" => {
                let mut d = raw_srv(0, 16);
                d.Format = DXGI_FORMAT_R16G16B16A16_UINT;
                d.Anonymous.Buffer = D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 16, StructureByteStride: 32, Flags: D3D12_BUFFER_SRV_FLAGS(2) };
                dev.CreateShaderResourceView(&buffer(dev, 1024, none, def), Some(&d), slot);
            }
            "srv_buffer_typeless_not_raw" => {
                let mut d = raw_srv(0, 16);
                d.Anonymous.Buffer.Flags = D3D12_BUFFER_SRV_FLAG_NONE;
                dev.CreateShaderResourceView(&buffer(dev, 1024, none, def), Some(&d), slot);
            }
            "srv_buffer_typed_past_end" => {
                let mut d = raw_srv(200, 100);
                d.Format = DXGI_FORMAT_R32_UINT;
                d.Anonymous.Buffer.Flags = D3D12_BUFFER_SRV_FLAG_NONE;
                dev.CreateShaderResourceView(&buffer(dev, 1024, none, def), Some(&d), slot);
            }
            "srv_cube_of_one_slice" => {
                let d = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURECUBE,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { TextureCube: D3D12_TEXCUBE_SRV { MostDetailedMip: 0, MipLevels: 1, ResourceMinLODClamp: 0.0 } },
                };
                dev.CreateShaderResourceView(&texture(dev, 1), Some(&d), slot);
            }
            "srv_mapping_zero" => {
                let mut d = raw_srv(0, 16);
                d.Shader4ComponentMapping = 0;
                dev.CreateShaderResourceView(&buffer(dev, 1024, none, def), Some(&d), slot);
            }
            "uav_buffer_xbox_strided_flag" => {
                let mut d = raw_uav(0, 16);
                d.Format = DXGI_FORMAT_R16G16B16A16_UINT;
                d.Anonymous.Buffer = D3D12_BUFFER_UAV { FirstElement: 0, NumElements: 16, StructureByteStride: 32, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAGS(2) };
                dev.CreateUnorderedAccessView(&buffer(dev, 1024, uav, def), None, Some(&d), slot);
            }
            "copy_texture_past_end" => {
                let (a, b) = (texture(dev, 1), texture(dev, 1));
                let loc = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::ManuallyDrop::new(Some(r.clone())), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 } };
                l.ResourceBarrier(&[transition(&a, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE), transition(&b, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                l.CopyTextureRegion(&loc(&b), 32, 32, 0, &loc(&a), None);
                std::mem::forget((a, b));
            }
            "copy_buffer_same_resource" => {
                let a = buffer(dev, 1000, uav, def);
                l.ResourceBarrier(&[transition(&a, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST), transition(&a, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                l.CopyBufferRegion(&a, 0, &a, 0, 1000);
                std::mem::forget(a);
            }
            "copy_buffer_in_range" | "copy_buffer_past_end" | "copy_buffer_zero_bytes" => {
                let (dst, ring) = (buffer(dev, 1000, uav, def), buffer(dev, 65536, none, D3D12_HEAP_TYPE_UPLOAD));
                let (at, n) = match shape {
                    "copy_buffer_in_range" => (0, 1000),
                    "copy_buffer_past_end" => (512, 1000),
                    _ => (0, 0),
                };
                l.ResourceBarrier(&[transition(&dst, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                l.CopyBufferRegion(&dst, at, &ring, 256, n);
                l.ResourceBarrier(&[transition(&dst, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
                std::mem::forget((dst, ring));
            }
            "barrier_uav_pair" | "barrier_duplicate" => {
                let (a, b) = (buffer(dev, 1000, uav, def), buffer(dev, 1000, uav, def));
                let second = if shape == "barrier_duplicate" { &a } else { &b };
                l.ResourceBarrier(&[transition(&a, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS), transition(second, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
                l.ResourceBarrier(&[transition(&a, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON), transition(second, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)]);
                std::mem::forget((a, b));
            }
            "barrier_upload_heap" => {
                let a = buffer(dev, 1000, none, D3D12_HEAP_TYPE_UPLOAD);
                l.ResourceBarrier(&[transition(&a, D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_COPY_DEST)]);
                l.ResourceBarrier(&[transition(&a, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_GENERIC_READ)]);
                std::mem::forget(a);
            }
            "viewports_17" => l.RSSetViewports(&[D3D12_VIEWPORT { Width: 64.0, Height: 64.0, MaxDepth: 1.0, ..Default::default() }; 17]),
            "viewport_nan" => l.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: f32::NAN, Width: -64.0, Height: f32::INFINITY, MinDepth: 2.0, MaxDepth: -1.0, ..Default::default() }]),
            "scissors_17" => l.RSSetScissorRects(&[windows::Win32::Foundation::RECT { left: 0, top: 0, right: 64, bottom: 64 }; 17]),
            "index_buffer_format_0" => {
                let b = buffer(dev, 1024, none, def);
                l.IASetIndexBuffer(Some(&D3D12_INDEX_BUFFER_VIEW { BufferLocation: b.GetGPUVirtualAddress(), SizeInBytes: 1024, Format: DXGI_FORMAT_UNKNOWN }));
                std::mem::forget(b);
            }
            "index_buffer_null" => l.IASetIndexBuffer(Some(&D3D12_INDEX_BUFFER_VIEW { BufferLocation: 0, SizeInBytes: 0, Format: DXGI_FORMAT_R16_UINT })),
            "topology_undefined" => l.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(0)),
            "topology_out_of_range" => l.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(200)),
            "om_unwritten_rtv" => {
                let h: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 4, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE, NodeMask: 0 }).map_err(|e| e.to_string())?;
                let handle = h.GetCPUDescriptorHandleForHeapStart();
                l.OMSetRenderTargets(1, Some(&handle), false, None);
                std::mem::forget(h);
            }
            "dispatch_in_range" | "dispatch_70000_groups" | "dispatch_zero_groups" => {
                let keep = compute_ready(rig)?;
                l.Dispatch(match shape { "dispatch_in_range" => 4, "dispatch_70000_groups" => 70000, _ => 0 }, 1, 1);
                std::mem::forget(keep);
            }
            other => return Err(format!("no such shape: {other}")),
        }
    }
    Ok(())
}

fn hr(r: &windows::core::Result<()>) -> String {
    match r {
        Ok(()) => "ok".into(),
        Err(e) => format!("{:#010x}", e.code().0 as u32),
    }
}

fn run_shape(shape: &str, debug: bool) -> String {
    unsafe {
        if debug {
            let mut dbg: Option<ID3D12Debug> = None;
            if D3D12GetDebugInterface(&mut dbg).is_err() {
                return format!("RESULT {shape} debug=1 no debug layer on this PC");
            }
            dbg.unwrap().EnableDebugLayer();
        }
        let mut dev: Option<ID3D12Device> = None;
        if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
            return format!("RESULT {shape} debug={} no device", debug as u8);
        }
        let dev = dev.unwrap();
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
        let heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 16, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 }).unwrap();
        let rig = Rig { dev, queue, _alloc: alloc, list, heap };
        let made = make(&rig, shape);
        let after_call = hr(&rig.dev.GetDeviceRemovedReason());
        let closed = rig.list.Close();
        let after_close = hr(&rig.dev.GetDeviceRemovedReason());
        let mut ran = "not run".to_string();
        if closed.is_ok() {
            rig.queue.ExecuteCommandLists(&[Some(rig.list.cast::<ID3D12CommandList>().unwrap())]);
            if let Ok(f) = rig.dev.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) {
                let _ = rig.queue.Signal(&f, 1);
                let _ = f.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default());
            }
            ran = hr(&rig.dev.GetDeviceRemovedReason());
        }
        let mut messages = String::new();
        let mut count = 0;
        if debug {
            if let Ok(q) = rig.dev.cast::<ID3D12InfoQueue>() {
                for i in 0..q.GetNumStoredMessages() {
                    let mut len = 0usize;
                    let _ = q.GetMessage(i, None, &mut len);
                    let mut buf = vec![0u8; len];
                    let m = buf.as_mut_ptr() as *mut D3D12_MESSAGE;
                    if q.GetMessage(i, Some(m), &mut len).is_ok() && (*m).Severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0 {
                        count += 1;
                        if count <= 2 {
                            let text = std::ffi::CStr::from_ptr((*m).pDescription as *const std::ffi::c_char).to_string_lossy().replace(['\r', '\n'], " ");
                            messages.push_str(&format!(" | id {}: {}", (*m).ID.0, text.chars().take(260).collect::<String>()));
                        }
                    }
                }
            }
        }
        format!(
            "RESULT {shape} debug={} made={} removed_after_call={after_call} close={} removed_after_close={after_close} removed_after_run={ran} messages={count}{messages}",
            debug as u8,
            match &made { Ok(()) => "ok".to_string(), Err(e) => format!("failed({e})") },
            hr(&closed)
        )
    }
}

#[test]
#[ignore]
fn one_shape() {
    let Ok(shape) = std::env::var("BB_SHAPE") else { return };
    println!("{}", run_shape(&shape, std::env::var("BB_SHAPE_DEBUG").is_ok_and(|v| v == "1")));
}

fn child(shape: &str, debug: bool) -> String {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "one_shape", "--nocapture", "--test-threads=1"])
        .env("BB_SHAPE", shape)
        .env("BB_SHAPE_DEBUG", if debug { "1" } else { "0" })
        .output()
        .expect("the test binary runs itself");
    let text = String::from_utf8_lossy(&out.stdout);
    match text.lines().find_map(|l| l.find("RESULT ").map(|i| &l[i..])) {
        Some(l) => l.to_string(),
        None => format!("RESULT {shape} debug={} the process ended without a result (exit {:?})", debug as u8, out.status.code()),
    }
}

fn field<'a>(line: &'a str, name: &str) -> &'a str {
    line.split_whitespace().find_map(|w| w.strip_prefix(name).and_then(|w| w.strip_prefix('='))).unwrap_or("")
}

#[test]
#[ignore]
fn all_shapes() {
    for (shape, _) in SHAPES {
        println!("{}", child(shape, false));
        println!("{}", child(shape, true));
    }
}

#[test]
fn kept_shapes_are_clean_under_the_debug_layer() {
    for (shape, _) in SHAPES.iter().filter(|s| s.1) {
        let line = child(shape, true);
        if line.contains("no device") || line.contains("no debug layer") {
            println!("skipped: {line}");
            return;
        }
        println!("{line}");
        assert_eq!(field(&line, "made"), "ok", "{line}");
        assert_eq!(field(&line, "messages"), "0", "{line}");
        assert_eq!(field(&line, "close"), "ok", "{line}");
        assert_eq!(field(&line, "removed_after_run"), "ok", "{line}");
    }
}

#[test]
fn views_past_a_buffers_end_remove_the_device() {
    for shape in ["srv_raw_past_end", "uav_raw_past_end", "uav_raw_no_uav_flag", "srv_buffer_xbox_strided_flag"] {
        let line = child(shape, false);
        if line.contains("no device") {
            println!("skipped: {line}");
            return;
        }
        println!("{line}");
        assert_eq!(field(&line, "removed_after_call"), "0x887a0001", "{line}");
        assert_eq!(field(&line, "close"), "ok", "{line}");
    }
}
