//! Holo animation and adaptive CPU rasterization for the local Vodka compositor.

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, Ordering};

use viper::bone_rig::SegmentPiece;
use viper::glb::{GlbAsset, GlbError};
use viper::scene3d::{Instance, SceneCamera, MAX_INSTANCES, MAX_SLOTS};

use super::fallback_raster::RasterMesh;

// -------------------------------------------------------------------------------------------------
// D3D12 / DXGI ABI structs (Windows x64)
// -------------------------------------------------------------------------------------------------

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DxgiSampleDesc {
    pub count: u32,
    pub quality: u32,
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DxgiSwapChainDesc1 {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub stereo: i32,
    pub sample_desc: DxgiSampleDesc,
    pub buffer_usage: u32,
    pub buffer_count: u32,
    pub scaling: u32,
    pub swap_effect: u32,
    pub alpha_mode: u32,
    pub flags: u32,
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct D3D12CommandQueueDesc {
    pub type_: i32,
    pub priority: i32,
    pub flags: u32,
    pub node_mask: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3D12HeapProperties {
    pub type_: u32,
    pub cpu_page_property: u32,
    pub memory_pool_preference: u32,
    pub creation_node_mask: u32,
    pub visible_node_mask: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct D3D12ResourceDesc {
    pub dimension: u32,
    pub alignment: u64,
    pub width: u64,
    pub height: u32,
    pub depth_or_array_size: u16,
    pub mip_levels: u16,
    pub format: u32,
    pub sample_desc: DxgiSampleDesc,
    pub layout: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3D12ResourceTransitionBarrier {
    pub resource: *mut c_void,
    pub subresource: u32,
    pub state_before: u32,
    pub state_after: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3D12ResourceBarrier {
    pub type_: u32,
    pub flags: u32,
    pub transition: D3D12ResourceTransitionBarrier,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3D12SubresourceFootprint {
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub row_pitch: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3D12PlacedSubresourceFootprint {
    pub offset: u64,
    pub footprint: D3D12SubresourceFootprint,
    pub _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3D12TextureCopyLocationSubresource {
    pub resource: *mut c_void,
    pub type_: u32,
    pub _pad0: u32,
    pub subresource_index: u32,
    pub _union_pad: [u32; 7],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct D3D12TextureCopyLocationFootprint {
    pub resource: *mut c_void,
    pub type_: u32,
    pub _pad0: u32,
    pub placed: D3D12PlacedSubresourceFootprint,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct D3D12Box {
    pub left: u32,
    pub top: u32,
    pub front: u32,
    pub right: u32,
    pub bottom: u32,
    pub back: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct D3D12Range {
    pub begin: usize,
    pub end: usize,
}

// -------------------------------------------------------------------------------------------------
// Shared cross-thread state (game tick thread -> DXGI Present thread)
// -------------------------------------------------------------------------------------------------

struct SyncCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

struct SharedScene {
    meshes: Vec<Option<RasterMesh>>,
    camera: SceneCamera,
    instances: Vec<Instance>,
}

impl SharedScene {
    const fn new() -> Self {
        Self {
            meshes: Vec::new(),
            camera: SceneCamera {
                pos: [0.0; 3],
                fov_deg: 50.0,
                right: [1.0, 0.0, 0.0],
                time_hr: 12.0,
                forward: [0.0, 1.0, 0.0],
                fog_density: 0.0,
                up: [0.0, 0.0, 1.0],
                sun_elev: 0.0,
            },
            instances: Vec::new(),
        }
    }
}

static SCENE_LOCK: AtomicBool = AtomicBool::new(false);
static SCENE_DATA: SyncCell<SharedScene> = SyncCell(UnsafeCell::new(SharedScene::new()));
static HAS_FRAME: AtomicBool = AtomicBool::new(false);

#[inline]
fn try_lock(flag: &AtomicBool) -> bool {
    flag.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_ok()
}

#[inline]
fn spin_lock(flag: &AtomicBool) {
    while !try_lock(flag) {
        core::hint::spin_loop();
    }
}

#[inline]
fn unlock(flag: &AtomicBool) {
    flag.store(false, Ordering::Release);
}

/// Parses and stores a `.glb` / `.vrm` mesh in fallback slot `slot` (`0..MAX_SLOTS`).
/// Returns `(raster_verts, raster_tris, decoded_textures)` on success.
pub fn register_glb_bytes(slot: u32, bytes: &[u8]) -> Result<(usize, usize, usize), GlbError> {
    if slot >= MAX_SLOTS {
        return Err(GlbError::InvalidAccessor);
    }
    let mesh = RasterMesh::from_glb_bytes(bytes)?;
    let stats = (mesh.positions.len(), mesh.triangle_count(), mesh.textures.len());

    spin_lock(&SCENE_LOCK);
    unsafe {
        let s = &mut *SCENE_DATA.0.get();
        if s.meshes.len() < MAX_SLOTS as usize {
            s.meshes.resize(MAX_SLOTS as usize, None);
        }
        s.meshes[slot as usize] = Some(mesh);
        if let Ok(asset)=GlbAsset::from_bytes_with_coords(bytes,viper::glb::CoordSystem::GltfYUp){build_skin(slot,&asset)}
    }
    unlock(&SCENE_LOCK);
    Ok(stats)
}

/// Publishes the current frame's camera and instances for the D3D12 `Present` hook to render.
/// Registers one rig segment of the model already loaded in slot `whole_slot` into `slot`,
/// sharing that model's decoded textures. Returns the segment's triangle count.
pub fn register_segment(slot: u32, whole_slot: u32, asset: &GlbAsset, piece: &SegmentPiece) -> Result<usize, GlbError> {
    if slot >= MAX_SLOTS || whole_slot >= MAX_SLOTS {
        return Err(GlbError::InvalidAccessor);
    }
    spin_lock(&SCENE_LOCK);
    let res = unsafe {
        let s = &mut *SCENE_DATA.0.get();
        if s.meshes.len() < MAX_SLOTS as usize {
            s.meshes.resize(MAX_SLOTS as usize, None);
        }
        match s.meshes[whole_slot as usize].as_ref() {
            Some(whole) => RasterMesh::from_segment(asset, piece, whole).map(|m| {
                let tris = m.triangle_count();
                if let Some(skin)=(&mut *SKIN.0.get()).as_mut(){if skin.whole==whole_slot{skin.attach(slot,piece)}}
                s.meshes[slot as usize] = Some(m);
                tris
            }),
            None => Err(GlbError::EmptyMesh),
        }
    };
    unlock(&SCENE_LOCK);
    res
}

use super::fallback_raster::{Rasterizer,extract_opaque_spans,MAX_SPANS_PER_FRAME};
use core::sync::atomic::AtomicUsize;
static TARGET:AtomicUsize=AtomicUsize::new(0);
type Target=unsafe extern "C" fn(u32,u32,u32,u32,*const u8,*const [u32;3],u32)->u64;
static RASTER:SyncCell<Rasterizer>=SyncCell(UnsafeCell::new(Rasterizer::new()));
static FIRST:AtomicBool=AtomicBool::new(true);
fn output()->Option<Target>{
    let p=TARGET.load(Ordering::Acquire);
    if p==0 {None} else {Some(unsafe{core::mem::transmute::<usize,Target>(p)})}
}
pub fn install_hooks()->Result<(),String>{
    if output().is_some(){return Ok(())}
    let p=unsafe{viper_rt::win32::resolve_proc("vodka.exe","HoloSubmitV1")};
    if let Some(addr)=p{
        TARGET.store(addr as usize,Ordering::Release);
        viper::log!("Holo: connected to the Vodka compositor");
        Ok(())
    }else{Err(String::from("Use the Holo build of Vodka"))}
}
pub fn is_installed()->bool{output().is_some()}
pub fn uninstall(){clear();TARGET.store(0,Ordering::Release);}
pub fn clear(){
    if HAS_FRAME.swap(false,Ordering::AcqRel){
        if let Some(call)=output(){unsafe{call(0,0,0,0,core::ptr::null(),core::ptr::null(),0);}}
    }
}
pub fn submit(camera:&SceneCamera,instances:&[Instance]){
    let Some(call)=output() else{return};
    if instances.is_empty(){clear();return}
    let size=unsafe{call(1,0,0,0,core::ptr::null(),core::ptr::null(),0)};
    let (w,h)=((size>>32) as u32,size as u32);
    if w<64||w>8192||h<64||h>4320||!try_lock(&SCENE_LOCK){return}
    let started=viper_rt::sys::now_us();
    let s=unsafe{&mut *SCENE_DATA.0.get()};
    let avatar=unsafe{&*SKIN.0.get()}.as_ref().and_then(|skin|skin.deform(&mut s.meshes,instances));
    let poses_count=instances.iter().filter(|a|a.mesh_id!=u32::MAX).count();let instances=if let Some(ref one)=avatar {core::slice::from_ref(one)}else{instances};
    let raster=unsafe{&mut *RASTER.0.get()};
    // Keep full detail for distant views. Limit sample density on expensive close-ups.
    static REDUCED: AtomicBool=AtomicBool::new(false);
    let low=REDUCED.load(Ordering::Relaxed) && w%2==0 && h%2==0;
    let div=if low {2}else{1};
    let Some(reg)=raster.render_scene(&s.meshes,camera,instances,w/div,h/div) else{unlock(&SCENE_LOCK);clear();return};
    let mut rows=Vec::new();
    let width=reg.width as usize;
    for y in 0..reg.height{
        let j=y as usize*width;
        extract_opaque_spans(&raster.depth[j..j+width],y,MAX_SPANS_PER_FRAME,&mut rows);
    }
    let spent=viper_rt::sys::now_us().saturating_sub(started);
    static AVG: AtomicUsize=AtomicUsize::new(12000);
    let avg=(AVG.load(Ordering::Relaxed)*5+spent.min(80000) as usize)/6;
    AVG.store(avg,Ordering::Relaxed);
    if !low && avg>15000 { REDUCED.store(true,Ordering::Relaxed); AVG.store(8000,Ordering::Relaxed); }
    if low && avg<4700 { REDUCED.store(false,Ordering::Relaxed); AVG.store(10000,Ordering::Relaxed); }
    if low {
        // Expand only visible spans. Interpolate inside each span without blending in the background.
        static BIG:SyncCell<Vec<[u8;4]>>=SyncCell(UnsafeCell::new(Vec::new()));
        let dst=unsafe{&mut *BIG.0.get()};
        let n=width*2;
        dst.resize(n*reg.height as usize*2,[0,0,0,0]);
        let src=&raster.pixels;
        let mut spans=Vec::<[u32;3]>::with_capacity(rows.len()*2);
        #[inline(always)]
        fn blend(a:[u8;4],b:[u8;4])->[u8;4] {
            let a=u32::from_le_bytes(a);
            let b=u32::from_le_bytes(b);
            ((a&b)+(((a^b)&0xfefefefe)>>1)).to_le_bytes()
        }
        for &(y,l,r) in rows.iter().take(MAX_SPANS_PER_FRAME/2){
            let offset=y as usize*width;
            let below=if y+1<reg.height{offset+width}else{offset};
            let i=offset*4;
            for x in l as usize..r as usize{
                let u=offset+x;
                let v=below+x;
                let d=i+x*2;
                let a=src[u];
                let b=if x+1<r as usize{blend(a,src[u+1])}else{a};
                let c=if src[v][3]!=0{blend(a,src[v])}else{a};
                let e=if x+1<r as usize && src[v+1][3]!=0 {blend(c,blend(src[u+1],src[v+1]))}else{c};
                dst[d]=a;dst[d+1]=b;dst[d+n]=c;dst[d+n+1]=e;
            }
            spans.push([y*2,l*2,r*2]);spans.push([y*2+1,l*2,r*2]);
        }
        unsafe{call(reg.x*2,reg.y*2,reg.width*2,reg.height*2,dst.as_ptr().cast::<u8>(),spans.as_ptr(),spans.len() as u32);}
    } else {
        let spans:Vec<[u32;3]>=rows.iter().map(|&(y,l,r)|[y,l,r]).collect();
        unsafe{call(reg.x,reg.y,reg.width,reg.height,raster.pixels.as_ptr().cast::<u8>(),spans.as_ptr(),spans.len() as u32);}
    }
    let span_count=rows.len();
    static STATS:SyncCell<(u64,u64,u64)>=SyncCell(UnsafeCell::new((0,0,0)));
    let stat=unsafe{&mut *STATS.0.get()};
    let now=viper_rt::sys::now_us();
    if stat.0==0 {stat.0=now;} else {
        stat.1+=1; stat.2+=now.saturating_sub(started);
        if stat.1>=90 {
            viper::log!("Holo: {} updates in {} ms, mean render {} us, {} transforms",stat.1,(now-stat.0)/1000,stat.2/stat.1,poses_count);
            *stat=(now,0,0);
        }
    }
    HAS_FRAME.store(true,Ordering::Release);
    unlock(&SCENE_LOCK);
    if FIRST.swap(false,Ordering::AcqRel){viper::log!("Holo: smooth skin = {}, {} spans, {}x{} pixels",avatar.is_some(),span_count,reg.width,reg.height);}
}
struct Skin {
    pos:Vec<[f32;3]>, normals:Vec<[f32;3]>, joints:Vec<[u16;4]>, weights:Vec<[f32;4]>,
    pivots:Vec<[f32;3]>, slots:Vec<u32>, whole:u32
}
static SKIN:SyncCell<Option<Skin>>=SyncCell(UnsafeCell::new(None));
fn build_skin(slot:u32,asset:&GlbAsset){
    let pivots:Vec<[f32;3]>=asset.inverse_bind_matrices.iter().map(|m|[-m[12],-m[13],-m[14]]).collect();
    let count=pivots.len();
    if (count!=21 && count!=51) || asset.positions.len()!=12945{return;}
    let skin=Skin{pos:asset.positions.clone(),normals:asset.normals.clone(),joints:asset.joints.clone(),weights:asset.weights.clone(),pivots,slots:alloc::vec![u32::MAX;count],whole:slot};
    unsafe{*SKIN.0.get()=Some(skin);}
}
impl Skin {
    fn attach(&mut self, slot:u32, piece:&SegmentPiece){
        let vi=piece.verts[0] as usize;
        let p=self.pos[vi];
        let offset=piece.positions[0];
        for (i,pivot) in self.pivots.iter().enumerate(){
            if (0..3).all(|k|(p[k]-offset[k]-pivot[k]).abs()<0.0002){self.slots[i]=slot;break;}
        }
    }
    fn deform(&self,meshes:&mut [Option<RasterMesh>],poses:&[Instance])->Option<Instance>{
        let mesh=meshes.get_mut(self.whole as usize)?.as_mut()?;
        if mesh.positions.len()!=self.pos.len() || self.joints.len()!=self.pos.len(){return None}
        let lookup:Vec<Option<&Instance>>=self.slots.iter().map(|id|poses.iter().find(|inst|inst.mesh_id==*id)).collect();
        let root=lookup[0]?;
        if lookup.iter().filter(|v|v.is_some()).count()<15{return None}
        let mut one=*root;one.mesh_id=self.whole;one.scale=1.;one.flags=0;
        one.right=[-1.,0.,0.];one.forward=[0.,1.,0.];one.up=[0.,0.,1.];
        let mut lo=[f32::INFINITY;3];let mut hi=[f32::NEG_INFINITY;3];
        for (i,point) in self.pos.iter().enumerate(){
            let n=self.normals[i];
            let mut p=[0.;3];let mut normal=[0.;3];
            for a in 0..4{
                let w=self.weights[i][a];if w<0.000001{continue}
                let j=self.joints[i][a] as usize;
                let fallback=match j {21..=35=>8,36..=50=>12,5=>6,9=>10,1|2=>0,3=>2,_=>j.saturating_sub(1)};
                let j=if lookup[j].is_some(){j}else if lookup[fallback].is_some(){fallback}else{0};
                let tr=lookup[j]?;
                let o=self.pivots[j];
                for (k,axis) in [0usize,2,1].into_iter().enumerate(){
                    let dir=tr.right[axis]*(point[0]-o[0])+tr.forward[axis]*(point[2]-o[2])+tr.up[axis]*(point[1]-o[1]);
                    p[k]+=w*(tr.pos[axis]-root.pos[axis]+dir*tr.scale);
                    normal[k]+=w*(tr.right[axis]*n[0]+tr.forward[axis]*n[2]+tr.up[axis]*n[1]);
                }
            }
            for k in 0..3{lo[k]=lo[k].min(p[k]);hi[k]=hi[k].max(p[k]);}
            mesh.positions[i]=p;mesh.normals[i]=normal;
        }
        mesh.bounds_min=lo;mesh.bounds_max=hi;Some(one)
    }
}
