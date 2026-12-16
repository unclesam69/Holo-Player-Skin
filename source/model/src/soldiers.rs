//! Every ped around the player wears one of a set of `.glb` models (toml `npc_glbs`), swapped
//! natively into their own outfit drawables.
//!
//! Peds that show the same outfit share its drawables, so the choice is made per drawable set
//! (a stable hash of it picks the model) and each set is patched once. A set that streams out is
//! dropped without touching its memory and patched again when it comes back.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering::Relaxed;

use viper::native_mesh::{self, NativePedMeshSwap};
use viper::Game;

use viper::replace;

/// One replacement model, parsed once: the full mesh, then any reduced versions next to it
/// (`<stem>_mid.glb`, `<stem>_low.glb`, each with its `.tex`) for smaller outfit drawables.
struct Look {
    name: String,
    levels: Vec<(viper::glb::GlbAsset, Option<(u32, u32, Vec<u8>)>)>,
    /// Per level: the textures every swap of it shares (made on first use).
    shared: Vec<Option<SharedTex>>,
}

type SharedTex = (viper::textures::RuntimeTexture, [Option<viper::textures::RuntimeTexture>; 2]);

/// Makes a level's shared textures: its baked colour (white if none), a flat normal map and a
/// dull specular map.
fn make_shared(g: &Game<'_>, name: &str, tex: Option<&(u32, u32, Vec<u8>)>) -> Option<SharedTex> {
    let solid = |n: &str, px: [u8; 4]| {
        let v: Vec<u8> = (0..16).flat_map(|_| px).collect();
        g.create_texture(n, 4, 4, &v).ok()
    };
    let diffuse = match tex {
        Some((w, h, px)) => g.create_texture(name, *w, *h, px).ok()?,
        None => solid(name, [255, 255, 255, 255])?,
    };
    Some((diffuse, [solid(&alloc::format!("{name}_n"), [128, 128, 255, 255]), solid(&alloc::format!("{name}_s"), [40, 40, 40, 255])]))
}

#[derive(Default)]
pub struct Npcs {
    looks: Vec<Look>,
    /// (drawable set, swap). The set is the key; the swap holds the restore data.
    done: Vec<(Vec<usize>, NativePedMeshSwap)>,
    /// Sets an install failed on (not retried until they change).
    failed: Vec<Vec<usize>>,
    pub radius: f32,
    /// Models never swapped (the player's own, e.g. Jason, and the one kept aside).
    pub skip_models: Vec<u64>,
    tex_seq: u32,
    /// MID and LOW textures of every character packed into one 1024² atlas (their UVs remapped),
    /// so one borrowed textured shader group per vertex layout serves all characters.
    atlas: Option<(u32, u32, Vec<u8>)>,
    atlas_tex: Option<SharedTex>,
    /// The look whose level 0 lives in the atlas (the player's).
    atlas_player: Option<usize>,
    cooldown: u32,
    diag: u32,
    /// Peds whose other components we hid (first backup kept, to restore on unload).
    hidden: Vec<(usize, native_mesh::PedComponentGuard)>,
    /// Patched drawables and the character each holds.
    owned: Vec<(usize, usize)>,
    /// toml `player_glb`: the player wears this model too (same native path as the NPCs).
    pub player_glb: Option<String>,
    /// Host drawables: (drawable, character, detail level of the mesh written).
    hostinfo: Vec<(usize, usize, usize)>,
    /// Borrowed diffuse shader groups: (character, level, group, shader index, bound?).
    /// Borrowed textured shader groups: (character, level, group, shader index, bound, vertex channel mask).
    groups: Vec<(usize, usize, usize, u16, bool, u64)>,
    /// Drawables pointed at a borrowed group: (drawable, old group, old shader indices).
    retargeted: Vec<(usize, usize, Vec<(usize, u16)>)>,
    group_tex: native_mesh::ShaderTextureBackup,
    player: Option<NativePedMeshSwap>,
    /// Frames to wait before retrying a failed player swap (the player may not be streamed yet).
    player_retry: u32,
    /// Ped texture table slots we wrote: (address, original, ours).
    tex_slots: Vec<(usize, usize, usize)>,
    tex_logged: u32,
    /// Per-draw texture overrides gathered this scan: (setter arg, component, diffuse, bump, spec).
    tex_map: Vec<(usize, usize, usize, usize, usize)>,
    /// toml `npc_borrow_mid`: draw MID parts with a borrowed textured shader group.
    pub borrow_mid: bool,
    /// toml `npc_hold_hd`: keep swapped soldiers' HD parts loaded and drawn at every distance.
    pub hold_hd: bool,
    /// toml `npc_debug_red`: bind a solid red texture on the MID parts' groups (diagnostic).
    pub debug_red: bool,
    red_tex: Option<viper::textures::RuntimeTexture>,
    /// Per-ped entry shader-group slots pointed at a borrowed DiffuseTex group:
    /// (entry, byte offset 0x08 or 0x20, original sg, borrowed sg).
    borrowed_entries: Vec<(usize, usize, usize, usize)>,
    dumps: u32,
    /// DwdStore slots held loaded (swapped soldiers' HD parts).
    held: Vec<u32>,
    list_dumps: u32,
    /// Per-ped outfit entries forced to draw HD at every distance: (entry, HD drawable, old LOW/MID drawable + group).
    forced: Vec<(usize, usize, [usize; 4])>,
    /// Per-ped `*(rd + 0x10) + comp * 16` (`meta10`) first two u32s copied from Jason:
    /// (addr, orig [u32; 2], ours [u32; 2]).
    meta_patched: Vec<(usize, [u32; 2], [u32; 2])>,
    /// Player component index whose full-RGB material/palette state is lent to swapped soldiers.
    lender_comp: Option<usize>,
    /// Shared swapped drawables whose model bone palette was replaced: (drawable, orig_u16, own_u16).
    own_pals: Vec<(usize, Vec<u16>, Vec<u16>)>,
    /// Per-ped cached palette maps rewritten to match `own_pals`: (addr, original u16 slice).
    palmap_rewritten: Vec<(usize, Vec<u16>)>,
    /// `(ped_draw_handler, drawable)` pairs already checked for cached palette maps (scan once).
    palmap_checked: Vec<(usize, usize)>,
}

fn load_level(file: &str) -> Option<(viper::glb::GlbAsset, Option<(u32, u32, Vec<u8>)>)> {
    let full = replace::resolve_glb_path(file);
    let bytes = crate::model_file::read(&full, "npc model").ok()?;
    let mut asset = match viper::glb::GlbAsset::from_bytes_with_coords(&bytes, viper::glb::CoordSystem::GltfYUp) {
        Ok(a) => a,
        Err(e) => {
            viper::log!("model-replacement: npc model {full}: {e}");
            return None;
        }
    };
    if !asset.has_skin_weights() {
        asset.auto_skin_humanoid();
    }
    let tex_path = match full.rfind('.') {
        Some(i) => alloc::format!("{}.tex", &full[..i]),
        None => alloc::format!("{full}.tex"),
    };
    let tw: Vec<u16> = tex_path.encode_utf16().collect();
    let tex = viper_rt::sys::read_file(&viper_rt::sys::WidePath::join(&[&tw], ""), 4096 * 4096 * 4 + 8).and_then(|b| {
        if b.len() < 8 {
            return None;
        }
        let w = u32::from_le_bytes(b[0..4].try_into().ok()?);
        let h = u32::from_le_bytes(b[4..8].try_into().ok()?);
        (b.len() == 8 + (w as usize) * (h as usize) * 4).then(|| (w, h, b[8..].to_vec()))
    });
    // Vertex colours sampled from the baked texture: some NPC outfit shaders take their colour
    // from COLOR0 rather than a diffuse texture.
    if let (true, Some((w, h, px))) = (asset.colors.is_empty(), tex.as_ref()) {
        let (w, h) = (*w as usize, *h as usize);
        asset.colors = asset
            .uvs
            .iter()
            .map(|uv| {
                let x = ((uv[0] - (uv[0] as i32) as f32).abs() * w as f32) as usize;
                let y = ((uv[1] - (uv[1] as i32) as f32).abs() * h as f32) as usize;
                let i = (y.min(h - 1) * w + x.min(w - 1)) * 4;
                [px[i], px[i + 1], px[i + 2], 255]
            })
            .collect();
    }
    Some((asset, tex))
}

fn load_look(file: &str) -> Option<Look> {
    let mut levels = alloc::vec![load_level(file)?];
    let stem = file.strip_suffix(".glb").unwrap_or(file);
    for suffix in ["_mid", "_low"] {
        if let Some(l) = load_level(&alloc::format!("{stem}{suffix}.glb")) {
            levels.push(l);
        }
    }
    let n = levels.len();
    Some(Look { name: String::from(file), levels, shared: alloc::vec![None; n] })
}

/// FNV-1a over the set's addresses.
fn pick(set: &[usize], n: usize) -> usize {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for &a in set {
        for b in (a as u64).to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01B3);
        }
    }
    (h % n as u64) as usize
}

/// Whether a shader from vertex layout `lender` can draw a mesh with vertex layout `target`.
/// Every channel `lender` expects (including UV channels 28..=31) must be present in `target`;
/// tangent channels 9 and 10 are ignored because `native_mesh` packs valid tangents in both.
fn layout_compatible(lender: u64, target: u64) -> bool {
    const IGNORE: u64 = (1 << 9) | (1 << 10);
    let req = lender & !IGNORE;
    (req & target) == req
}

/// Packs each character's MID texture into a 512² quadrant and its LOW texture into a 256²
/// cell of the fourth quadrant, remapping those levels' UVs. Needs at most 3 characters with
/// all three levels textured.
fn build_atlas(looks: &mut [Look], player: Option<usize>) -> Option<(u32, u32, Vec<u8>)> {
    // 2048²: the player's look at full detail (level 0, 1024²) top-left, each character's MID
    // at 512² and LOW at 256² on the right. Every swap that shares a shader group with the
    // player (MID soldiers draw with the player's part's group) samples this one texture.
    const N: usize = 2048;
    if looks.is_empty() || looks.len() > 4 || looks.iter().any(|l| l.levels.len() < 3 || l.levels[1..3].iter().any(|v| v.1.is_none())) {
        return None;
    }
    let mut px = alloc::vec![0u8; N * N * 4];
    for (c, look) in looks.iter_mut().enumerate() {
        let mut cells: Vec<(usize, usize, usize, usize)> =
            alloc::vec![(1, 1024 + (c % 2) * 512, (c / 2) * 512, 512), (2, 1024 + c * 256, 1024, 256)];
        if look.levels[0].1.is_some() {
            if player == Some(c) {
                cells.push((0, 0, 0, 1024));
            } else {
                // Pack non-player HD textures (512²) into the free bottom-left quadrant (0..1024, 1024..2048)
                // so HD soldiers can share Jason's exact full-RGB shader group and 2048² atlas too.
                let slot_idx = if player.is_some_and(|p| c > p) { c - 1 } else { c };
                cells.push((0, (slot_idx % 2) * 512, 1024 + (slot_idx / 2) * 512, 512));
            }
        }
        for (lv, ox, oy, cs) in cells {
            let (tw, th, tp) = look.levels[lv].1.take()?;
            let (tw, th) = (tw as usize, th as usize);
            for y in 0..cs {
                let sy = (y * th / cs).min(th - 1);
                for x in 0..cs {
                    let sx = (x * tw / cs).min(tw - 1);
                    let si = (sy * tw + sx) * 4;
                    let di = ((oy + y) * N + ox + x) * 4;
                    px[di..di + 4].copy_from_slice(&tp[si..si + 4]);
                }
            }
            let (fx, fy, fs) = (ox as f32 / N as f32, oy as f32 / N as f32, cs as f32 / N as f32);
            for uv in look.levels[lv].0.uvs.iter_mut() {
                let u = uv[0].clamp(0.0, 1.0);
                let v = uv[1].clamp(0.0, 1.0);
                *uv = [fx + u * fs, fy + v * fs];
            }
        }
    }
    Some((N as u32, N as u32, px))
}

impl Npcs {
    /// Sets the model list; restores everything when it changes.
    pub fn set_models(&mut self, g: &Game<'_>, files: &[String]) {
        if files.len() == self.looks.len() && files.iter().zip(&self.looks).all(|(f, l)| *f == l.name) {
            return;
        }
        self.restore(g);
        self.looks = files.iter().filter_map(|f| {
            let l = load_look(f);
            viper::log!(
                "model-replacement: npc model {f}: {}",
                match &l {
                    Some(l) => alloc::format!("{} detail level(s)", l.levels.len()),
                    None => String::from("NOT FOUND"),
                }
            );
            l
        }).collect();
        let player = self.player_glb.as_ref().and_then(|n| self.looks.iter().position(|l| &l.name == n));
        self.atlas = build_atlas(&mut self.looks, player);
        self.atlas_player = player;
        if let Some((w, _, px)) = self.atlas.as_ref() {
            let at = |x: usize, y: usize| { let i = (y * *w as usize + x) * 4; [px[i], px[i + 1], px[i + 2], px[i + 3]] };
            viper::dlog!("model-replacement: atlas samples c0 {:?} c1 {:?} c2 {:?} low0 {:?}", at(256, 256), at(768, 256), at(256, 768), at(640, 640));
        }
        self.atlas_tex = None;
        viper::dlog!("model-replacement: MID/LOW texture atlas: {}", if self.atlas.is_some() { "built" } else { "not used" });
    }

    /// The atlas's runtime texture (made on first use).
    fn atlas_shared(&mut self, g: &Game<'_>) -> Option<SharedTex> {
        if self.atlas_tex.is_none() {
            let a = self.atlas.as_ref()?;
            self.tex_seq = self.tex_seq.wrapping_add(1);
            let name = alloc::format!("viper_atlas_{:x}_{}", viper_rt::sys::now_ms() & 0xFFFF_FFFF, self.tex_seq);
            self.atlas_tex = make_shared(g, &name, Some(a));
        }
        self.atlas_tex
    }

    #[allow(dead_code)]
    pub fn active(&self) -> bool {
        !self.looks.is_empty()
    }

    /// Patches at most one new drawable set per call.
    pub fn tick(&mut self, g: &Game<'_>) {
        if self.looks.is_empty() {
            return;
        }
        // Bind each swap's baked texture once it has streamed in (cheap once bound).
        for (_, sw) in self.done.iter_mut() {
            sw.tick_texture(g);
        }
        if let Some(sw) = self.player.as_mut() {
            sw.tick_texture(g);
        }
        // Every borrowed group is one of the player's live shader groups. The game frees those
        // when the player's HD parts stream out (e.g. getting into a jet); soldiers still drawing
        // with a freed group crash the renderer (null shader array). Check every frame and drop
        // all borrowing the same frame; the next scan borrows again from what is live then.
        if !self.groups.is_empty() {
            let live = g.player().map(|me| native_mesh::ped_live_shader_groups(&me)).unwrap_or_default();
            if self.groups.iter().any(|x| !live.contains(&x.2)) {
                viper::log!("model-replacement: lender shader group gone (player parts streamed out): dropping borrowed groups");
                self.drop_borrowed();
            }
        }
        if viper::debug::enabled() && self.diag % 400 == 200 {
            if let Some((_, sw)) = self.done.last().filter(|(_, sw)| sw.is_live()) {
                for &sg in sw.host_sgs.iter().take(3) {
                    viper::dlog!("model-replacement:   host sg {sg:#x}: {}", native_mesh::describe_shader_group(sg));
                }
            }
        }
        // Every 20th frame only: the scan reads many pointers through memory checks.
        self.diag = self.diag.wrapping_add(1);
        if self.diag % 200 == 0 {
            self.palmap_checked.clear();
        }
        if self.diag % 20 != 0 {
            return;
        }
        // Sets that streamed out: forget them (their memory may belong to something else now).
        let before = self.done.len();
        if self.diag % 60 == 0 {
            self.done.retain(|(_, sw)| sw.is_live());
            // Rebuild which drawable holds which character from the live swaps (key: the
            // set's drawables, then slot, then character).
            self.owned.clear();
            for (key, sw) in &self.done {
                let li = key.last().copied().unwrap_or(0);
                for &h in &sw.hosts {
                    if let Some(&d) = key.get(h) {
                        self.owned.push((d, li));
                    }
                }
            }
            // A drawable that streamed out may come back holding another character.
            let owned = &self.owned;
            self.hostinfo.retain(|&(d, li, _)| owned.iter().any(|&(o, l)| o == d && l == li));
            self.retargeted.retain(|&(d, _, _)| owned.iter().any(|&(o, _)| o == d));
        }
        if self.diag % 60 == 0 {
            // A forced entry whose HD part streamed out (or is no longer ours) would draw a
            // freed drawable at MID/LOW: give that ped its own LOW/MID back.
            let owned = &self.owned;
            self.forced.retain(|&(e, hd, old)| {
                if !viper::native_vehicle::is_readable(e, 0x60) {
                    return false;
                }
                let r = |o: usize| unsafe { core::ptr::read_unaligned((e + o) as *const usize) };
                if r(0x30) == hd && owned.iter().any(|&(d, _)| d == hd) {
                    return true;
                }
                if r(0x18) == hd {
                    for (o, v) in [0x00usize, 0x08, 0x18, 0x20].into_iter().zip(old) {
                        unsafe { core::ptr::write_unaligned((e + o) as *mut usize, v) };
                    }
                }
                false
            });
        }
        if self.done.len() != before {
            viper::dlog!("model-replacement: {} npc outfit set(s) streamed out", before - self.done.len());
        }
        if self.cooldown > 0 {
            self.cooldown = self.cooldown.saturating_sub(20);
            return;
        }
        let Ok(me) = g.player() else { return };
        let Ok(pos) = me.position() else { return };
        // The player's own swap: HD outfit, any component, same textures as the NPCs.
        if let Some(name) = self.player_glb.clone() {
            if let Some(sw) = self.player.as_ref() {
                let hosts = sw.hosts.clone();
                let pp = native_mesh::ped_draw_handler(&me);
                match native_mesh::hide_ped_components_keep(&me, &hosts) {
                    Some(gd) if !self.hidden.iter().any(|(p, _)| *p == pp) => self.hidden.push((pp, gd)),
                    _ => {}
                }
                if !sw.is_live() {
                    self.player = None;
                }
            } else if self.player_retry > 0 {
                self.player_retry -= 1;
            } else {
                if let Some(li) = self.looks.iter().position(|l| l.name == name) {
                    if self.atlas_player == Some(li) && self.looks[li].shared[0].is_none() {
                        let a = self.atlas_shared(g);
                        self.looks[li].shared[0] = a;
                    }
                    let look = &mut self.looks[li];
                    if look.shared[0].is_none() {
                        self.tex_seq = self.tex_seq.wrapping_add(1);
                        let tn = alloc::format!("viper_pl_{:x}_{}", viper_rt::sys::now_ms() & 0xFFFF_FFFF, self.tex_seq);
                        look.shared[0] = make_shared(g, &tn, look.levels[0].1.as_ref());
                    }
                    if let Some(tex) = look.shared[0] {
                        let hosts = native_mesh::NATIVE_HOSTS_MASK.swap(0, Relaxed);
                        self.player = NativePedMeshSwap::install_multi_shared(g, &me, &look.levels[0].0, tex);
                        native_mesh::NATIVE_HOSTS_MASK.store(hosts, Relaxed);
                        viper::log!("model-replacement: player -> {name}: {}", if self.player.is_some() { "installed" } else { "FAILED" });
                        if self.player.is_none() {
                            self.player_retry = 30;
                        }
                        self.cooldown = 20;
                        return;
                    }
                }
            }
        }
        let peds = g.peds_near(pos, self.radius.max(10.0));
        // Drawables the player wears (any detail level): never patch a set that shares one, or
        // the player changes too (some heads/hands are shared with NPCs).
        let mine: Vec<usize> = [0x30usize, 0x18, 0x00]
            .iter()
            .flat_map(|&sl| native_mesh::ped_component_drawables_at(&me, sl))
            .filter(|&d| d != 0)
            .collect();
        // Outfit detail levels: HD within a few metres, MID beyond, LOW far away.
        // (LOW is skipped: it rarely fits even the smallest version, and each failed try costs
        // most of a second.)
        const SLOTS: [usize; 2] = [0x30, 0x18];
        // Soldiers: near the base every NPC (the troops that respond are several models);
        // elsewhere only the known military models and models sharing their outfit items.
        let near_base = (pos - viper::Vec3::new(-6956.0, -6403.0, 24.0)).length() < 1500.0;
        let soldiers = viper::outfit_drawables::soldier_model_hashes();
        // Each character lives in its own outfit component (patched once, shared by every ped
        // wearing it); each ped shows only the component of its own character, picked from the
        // ped's draw handler, so the squad is a mix. Visibility flags are per ped and the game
        // may reset them, so this runs on every scan.
        let n_looks = self.looks.len();
        self.tex_map.clear();
        let mut mat_targets: Vec<(usize, usize)> = Vec::new();
        let mut sg_overrides: Vec<(usize, usize)> = Vec::new();
        let pmasks: Vec<u64> = match self.player.as_ref().filter(|p| p.is_live()) {
            Some(p) => native_mesh::ped_spare_diffuse_groups_masked(&me, &p.hosts).into_iter().map(|x| x.2).collect(),
            None => Vec::new(),
        };
        if self.diag % 400 == 20 {
            viper::dlog!("model-replacement: player textured layouts {pmasks:x?}");
        }
        for ped in &peds {
            let pp = native_mesh::ped_draw_handler(ped);
            if pp == 0 {
                continue;
            }
            let want = pick(&[pp], n_looks);
            let mut hid = false;
            for slot in [0x30usize, 0x18] {
                let set = native_mesh::ped_component_drawables_at(ped, slot);
                let hosts: Vec<usize> =
                    (0..set.len()).filter(|&i| set[i] != 0 && self.owned.iter().any(|&(d, l)| d == set[i] && l == want)).collect();
                if hosts.is_empty() {
                    continue;
                }
                if !hid {
                    hid = true;
                    match native_mesh::hide_ped_components_keep(ped, &hosts) {
                        Some(g) if !self.hidden.iter().any(|(p, _)| *p == pp) => self.hidden.push((pp, g)),
                        _ => {}
                    }
                }
                // Colour: only the HD outfit shaders sample a DiffuseTex, so a swapped ped
                // draws its HD part (drawable + shader group) at the MID and LOW distances too.
                // The entries are per ped; the old values come back on unload.
                if viper::debug::enabled() && self.dumps < 3 {
                    self.dumps += 1;
                    for &h in hosts.iter().take(1) {
                        for e in native_mesh::ped_entry_addrs(ped, h).into_iter().take(1) {
                            let r = |o: usize| unsafe { core::ptr::read_unaligned((e + o) as *const usize) };
                            let q: Vec<usize> = (0..12).map(|i| r(i * 8)).collect();
                            let peek = |a: usize| -> alloc::string::String {
                                if viper::native_vehicle::is_readable(a, 0x40) {
                                    alloc::format!("{:x?}", unsafe { core::ptr::read_unaligned(a as *const [usize; 8]) })
                                } else {
                                    alloc::string::String::from("-")
                                }
                            };
                            viper::dlog!("model-replacement: slot {slot:#x} comp {h} entry {e:#x} qwords {q:x?}");
                            let rq = |a: usize| -> usize {
                                if viper::native_vehicle::is_readable(a, 8) { unsafe { core::ptr::read_unaligned(a as *const usize) } } else { 0 }
                            };
                            let x = q[10];
                            viper::dlog!("model-replacement:   +0x50 {x:#x} -> {}", peek(x));
                            for k in 0..6 {
                                let y = rq(x + k * 8);
                                if y > 0x1_0000_0000 && y != q[6] {
                                    viper::dlog!("model-replacement:     [{k}] {y:#x} -> {}", peek(y));
                                    for j in 0..8 {
                                        let z = rq(y + j * 8);
                                        if z > 0x1_0000_0000 && viper::native_vehicle::is_readable(z, 0x40) {
                                            viper::dlog!("model-replacement:       [{k}][{j}] {z:#x} -> {}", peek(z));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if (slot == 0x18 || slot == 0x30) && self.borrow_mid {
                    // Soldiers' outfit shaders (both HD and MID) lack a DiffuseTex (0xC8E8C282)
                    // sampler, so draw the part with Jason's proven full-RGB DiffuseTex shader
                    // group (already holding our 2048² shared atlas). CPedDrawHandler::DrawComponent
                    // prefers *(entry + 0x38/0x20/0x08) over *(drw + 0x10), so we never mutate
                    // *(d + 0x10).
                    // If an HD part ALREADY has a native DiffuseTex shader in its own group
                    // (e.g. civilian NPCs), leave it on its own shader group instead of borrowing.
                    let sg_off = if slot == 0x30 { 0x38usize } else { 0x20usize };
                    for &h in &hosts {
                        let d = set[h];
                        if slot == 0x30 {
                            let own_sg = native_mesh::ped_entry_addrs(ped, h)
                                .into_iter()
                                .next()
                                .map(|e| {
                                    self.borrowed_entries
                                        .iter()
                                        .find(|&&(ee, off, _, _)| ee == e && off == 0x38)
                                        .map(|&(_, _, orig, _)| orig)
                                        .unwrap_or_else(|| unsafe { core::ptr::read_unaligned((e + 0x38) as *const usize) })
                                })
                                .filter(|&p| p != 0)
                                .unwrap_or_else(|| {
                                    if viper::native_vehicle::is_readable(d + 0x10, 8) {
                                        unsafe { core::ptr::read_unaligned((d + 0x10) as *const usize) }
                                    } else {
                                        0
                                    }
                                });
                            if own_sg != 0 && native_mesh::sg_diffuse_shader(own_sg).is_some() {
                                continue;
                            }
                        }
                        let Some(&(_, li, lv)) = self.hostinfo.iter().rev().find(|x| x.0 == d) else {
                            if self.diag % 200 == 0 {
                                viper::dlog!("model-replacement: part {d:#x}: no host info ({} entries)", self.hostinfo.len());
                            }
                            continue;
                        };
                        let mask = viper::native_vehicle::drawable_attr_mask(d);
                        if mask == 0 {
                            continue;
                        }
                        let Some((sg, idx, lender)) = self.group_for(g, &me, li, lv, mask) else {
                            if self.diag % 200 == 0 {
                                viper::dlog!("model-replacement: part {d:#x} (slot {slot:#x} mask {mask:#x}, character {li} level {lv}): no borrowed group yet ({} held)", self.groups.len());
                            }
                            continue;
                        };
                        if !self.retargeted.iter().any(|x| x.0 == d) {
                            let idxs = native_mesh::set_all_geometry_shaders(d, idx);
                            viper::dlog!(
                                "model-replacement: {} part {d:#x} (mask {mask:#x}, character {li}) -> borrowed {sg:#x} shader {idx} (lender {lender:#x}, {} geometries)",
                                if slot == 0x30 { "hd" } else { "mid" },
                                idxs.len()
                            );
                            self.retargeted.push((d, 0, idxs));
                        }
                        if !mat_targets.contains(&(pp, h)) {
                            mat_targets.push((pp, h));
                        }
                        if !sg_overrides.iter().any(|&(dd, _)| dd == d) {
                            sg_overrides.push((d, sg));
                        }
                        // Copy Jason's `*(rd + 0x10) + comp * 16` first two u32s (passed to
                        // sub_145580080 / sub_145580730 right before sub_144E2F530).
                        if let Some(j_comp) = self.lender_comp {
                            let j_dh = native_mesh::ped_draw_handler(&me);
                            if let Some(j_rd) = native_mesh::render_data_ptrs(j_dh).into_iter().next() {
                                let j_meta_arr = if viper::native_vehicle::is_readable(j_rd + 0x10, 8) {
                                    unsafe { core::ptr::read_unaligned((j_rd + 0x10) as *const usize) }
                                } else {
                                    0
                                };
                                if j_meta_arr != 0 && viper::native_vehicle::is_readable(j_meta_arr + j_comp * 16, 8) {
                                    let j_m01 = unsafe { core::ptr::read_unaligned((j_meta_arr + j_comp * 16) as *const [u32; 2]) };
                                    for s_rd in native_mesh::render_data_ptrs(pp) {
                                        let s_meta_arr = if viper::native_vehicle::is_readable(s_rd + 0x10, 8) {
                                            unsafe { core::ptr::read_unaligned((s_rd + 0x10) as *const usize) }
                                        } else {
                                            0
                                        };
                                        if s_meta_arr != 0 && viper::native_vehicle::is_readable(s_meta_arr + h * 16, 8) {
                                            let dst = s_meta_arr + h * 16;
                                            let cur = unsafe { core::ptr::read_unaligned(dst as *const [u32; 2]) };
                                            if cur != j_m01 {
                                                if !self.meta_patched.iter().any(|&(a, _, _)| a == dst) {
                                                    self.meta_patched.push((dst, cur, j_m01));
                                                }
                                                unsafe { core::ptr::write_unaligned(dst as *mut [u32; 2], j_m01) };
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        for e in native_mesh::ped_entry_addrs(ped, h) {
                            let cur_sg = unsafe { core::ptr::read_unaligned((e + sg_off) as *const usize) };
                            if cur_sg != sg {
                                if !self.borrowed_entries.iter().any(|&(ee, off, _, _)| ee == e && off == sg_off) {
                                    self.borrowed_entries.push((e, sg_off, cur_sg, sg));
                                }
                                unsafe { core::ptr::write_unaligned((e + sg_off) as *mut usize, sg) };
                            }
                            if slot == 0x18 {
                                // Also point COMP_SG_LOW (+0x08) when LOW shares this drawable or is empty/swapped.
                                let d_low = unsafe { core::ptr::read_unaligned((e + 0x00) as *const usize) };
                                if d_low == 0 || d_low == d || self.owned.iter().any(|&(o, _)| o == d_low) {
                                    let cur_low = unsafe { core::ptr::read_unaligned((e + 0x08) as *const usize) };
                                    if cur_low != sg {
                                        if !self.borrowed_entries.iter().any(|&(ee, off, _, _)| ee == e && off == 0x08) {
                                            self.borrowed_entries.push((e, 0x08, cur_low, sg));
                                        }
                                        unsafe { core::ptr::write_unaligned((e + 0x08) as *mut usize, sg) };
                                    }
                                }
                            }
                        }
                    }
                }
                // Per-ped cached palette maps (`*(rd + 0x90)`): rewrite any soldier sharing a
                // swapped drawable whose `grmModel` bone palette was replaced with `own_palette`
                // (scanned at most once per `(pp, d)` pair to avoid repeated VirtualQuery stalls).
                // The game rebuilds these maps (new allocation) when parts stream; key the cache on
                // the current `rd + 0x90` pointers so a rebuilt map is rewritten again.
                let pm_sig = native_mesh::render_data_ptrs(pp).iter().fold(0usize, |a, &r| {
                    if viper::native_vehicle::is_readable(r + 0x90, 8) {
                        a.rotate_left(7) ^ unsafe { core::ptr::read_unaligned((r + 0x90) as *const usize) }
                    } else {
                        a
                    }
                });
                for &h in &hosts {
                    let d = set[h];
                    let key = (pp, d ^ pm_sig.rotate_left(17));
                    if self.palmap_checked.contains(&key) {
                        continue;
                    }
                    if let Some((_, orig_u16, own_u16)) = self.own_pals.iter().find(|x| x.0 == d) {
                        self.palmap_checked.push(key);
                        for m in native_mesh::find_cached_palette_maps_for_want(pp, orig_u16) {
                            if !self.palmap_rewritten.iter().any(|&(a, _)| a == m) {
                                let orig: Vec<u16> = (0..own_u16.len())
                                    .map(|k| unsafe { core::ptr::read_unaligned((m + k * 2) as *const u16) })
                                    .collect();
                                for (k, &bi) in own_u16.iter().enumerate() {
                                    unsafe { core::ptr::write_unaligned((m + k * 2) as *mut u16, bi) };
                                }
                                self.palmap_rewritten.push((m, orig));
                            }
                        }
                    }
                }
                // Colour: the ped draw handler sets each component's textures per draw from the
                // ped's own texture table (`*(dh + 0x2F0 + 0x10) + comp * 0x80`: diffuse +0,
                // bump +0x10, spec +0x18, the outfit shaders' colour sampler 0x0149D3C3 +0x20),
                // overriding whatever the shader holds. Put this character's texture there (runs
                // after borrow_mid so the borrowed sg at e+0x20/e+0x08 is also protected).
                self.set_ped_textures(g, Some(ped), &set, &hosts);
                // Keep this ped's HD parts for the hosts loaded and in its entries, so the forced
                // HD draw below works at any distance (the game streams HD out beyond ~8 m).
                if self.hold_hd {
                    let streams = viper::outfit_drawables::ped_component_streams(ped);
                    for &h in &hosts {
                        let Some(&(_, objs, res, _)) = streams.get(h) else { continue };
                        let id = objs[0] & 0x3F_FFFF;
                        if id != 0x3F_FFFF && !self.held.contains(&id) && self.held.len() < 64 {
                            viper_rt::engine::dwd_hold(id, true);
                            self.held.push(id);
                            viper::dlog!("model-replacement: holding HD slot {id:#x} (comp {h}, loaded drawable {:#x})", res[0]);
                        }
                        let hd = res[0];
                        if hd != 0 {
                            for e in native_mesh::ped_entry_addrs(ped, h) {
                                let cur = unsafe { core::ptr::read_unaligned((e + 0x30) as *const usize) };
                                if cur == 0 && viper::native_vehicle::is_readable(hd + 0x10, 8) {
                                    let sg = unsafe { core::ptr::read_unaligned((hd + 0x10) as *const usize) };
                                    unsafe {
                                        core::ptr::write_unaligned((e + 0x30) as *mut usize, hd);
                                        core::ptr::write_unaligned((e + 0x38) as *mut usize, sg);
                                    }
                                }
                            }
                        }
                    }
                }
                if slot == 0x30 {
                    // The swapped HD part draws with a shader of its own group that samples
                    // DiffuseTex (some of the outfit's shaders have none), once per drawable.
                    for &h in &hosts {
                        let d = set[h];
                        if self.retargeted.iter().any(|x| x.0 == d) {
                            continue;
                        }
                        let Some(e) = native_mesh::ped_entry_addrs(ped, h).into_iter().next() else { continue };
                        let sg = unsafe { core::ptr::read_unaligned((e + 0x38) as *const usize) };
                        if let Some(idx) = native_mesh::sg_diffuse_shader(sg) {
                            let idxs = native_mesh::set_all_geometry_shaders(d, idx);
                            viper::dlog!("model-replacement: hd part {d:#x} -> diffuse shader {idx} of {sg:#x} ({} geometries, old {:?})", idxs.len(), idxs.iter().map(|x| x.1).collect::<Vec<_>>());
                            self.retargeted.push((d, 0, idxs));
                        }
                    }
                    if self.hold_hd {
                        for &h in &hosts {
                            for e in native_mesh::ped_entry_addrs(ped, h) {
                                if self.forced.iter().any(|x| x.0 == e) {
                                    continue;
                                }
                                let r = |o: usize| unsafe { core::ptr::read_unaligned((e + o) as *const usize) };
                                let (hd, sg) = (r(0x30), r(0x38));
                                if hd == 0 || sg == 0 {
                                    continue;
                                }
                                let old = [r(0x00), r(0x08), r(0x18), r(0x20)];
                                for (o, v) in [(0x00usize, hd), (0x08, sg), (0x18, hd), (0x20, sg)] {
                                    unsafe { core::ptr::write_unaligned((e + o) as *mut usize, v) };
                                }
                                self.forced.push((e, hd, old));
                            }
                        }
                    }
                }
            }
        }
        super::ped_tex::set_map(&self.tex_map);
        if let Some(p) = self.player.as_ref().filter(|p| p.is_live()) {
            let jason_dh = native_mesh::ped_draw_handler(&me);
            let comp = self.lender_comp.or_else(|| p.hosts.first().copied()).unwrap_or(0);
            super::ped_tex::set_mat_targets(&mat_targets);
            super::ped_tex::set_mat_lender(jason_dh, comp);
            super::ped_tex::set_sg_map(&sg_overrides);
        } else {
            super::ped_tex::set_mat_lender(0, 0);
            super::ped_tex::set_mat_targets(&[]);
            super::ped_tex::set_sg_map(&[]);
        }
        if viper::debug::enabled() && self.diag % 400 == 20 {
            use core::sync::atomic::Ordering::Relaxed as R;
            let last: Vec<(usize, usize)> = super::ped_tex::LAST.iter().map(|l| (l[0].load(R), l[1].load(R))).collect();
            let want: Vec<(usize, usize)> = self.tex_map.iter().take(4).map(|x| (x.0, x.1)).collect();
            viper::dlog!(
                "model-replacement: per-draw hook calls={} hits={} mat_calls={} mat_hits={} sg_calls={} sg_hits={} sg_n={} lender_comp={:?} targets={} last={last:x?} want={want:x?}",
                super::ped_tex::CALLS.load(R),
                super::ped_tex::HITS.load(R),
                super::ped_tex::MAT_CALLS.load(R),
                super::ped_tex::MAT_HITS.load(R),
                super::ped_tex::SG_CALLS.load(R),
                super::ped_tex::SG_HITS.load(R),
                sg_overrides.len(),
                self.lender_comp,
                mat_targets.len()
            );
        }
        for ped in peds {
            let Ok(m) = ped.entity().model() else { continue };
            if self.skip_models.contains(&m.hash()) || !(near_base || soldiers.contains(&m.hash())) {
                continue;
            }
            let pp = native_mesh::ped_draw_handler(&ped);
            let li = pick(&[pp], self.looks.len());
            for slot in SLOTS {
                let mut set = native_mesh::ped_component_drawables_at(&ped, slot);
                if set.iter().all(|&d| d == 0) {
                    continue;
                }
                // Already has a component holding this ped's character: nothing to install.
                if set.iter().any(|&d| d != 0 && self.owned.iter().any(|&(o, l)| o == d && l == li)) {
                    continue;
                }
                // Hosts: components not shared with the player and not holding another character.
                let allowed: u64 = set
                    .iter()
                    .enumerate()
                    .filter(|(i, d)| *i < 64 && **d != 0 && !mine.contains(d) && !self.owned.iter().any(|&(o, _)| o == **d))
                    .fold(0u64, |m, (i, _)| m | (1 << i));
                if allowed == 0 {
                    continue;
                }
                // A set that failed to install before: skip the scoring below (many checked reads).
                {
                    let mut key = set.clone();
                    key.push(slot);
                    key.push(li);
                    if self.failed.contains(&key) {
                        continue;
                    }
                }
                // One component per character (the largest free one at this detail level), so the
                // other characters still have room in this outfit.
                let lods = native_mesh::ped_component_lod_verts(&ped);
                let lv_i = if slot == 0x30 { 2 } else { 1 };
                // MID: prefer parts whose vertex layout a borrowed textured shader can read.
                let matching: u64 = if slot == 0x18 {
                    (0..set.len().min(64))
                        .filter(|&i| allowed & (1 << i) != 0 && {
                            let m = viper::native_vehicle::drawable_attr_mask(set[i]);
                            pmasks.iter().any(|&p| layout_compatible(p, m))
                        })
                        .fold(0u64, |m, i| m | (1 << i))
                } else {
                    0
                };
                if viper::debug::enabled() && slot == 0x18 && matching == 0 && self.diag % 200 == 0 {
                    let ms: Vec<u64> = (0..set.len().min(64))
                        .filter(|&i| allowed & (1 << i) != 0)
                        .map(|i| viper::native_vehicle::drawable_attr_mask(set[i]))
                        .collect();
                    viper::dlog!("model-replacement: no textured layout for MID parts {ms:x?} (player has {pmasks:x?})");
                }
                let allowed = if matching != 0 { matching } else { allowed };
                // Prefer components whose bone palette has >= 20 slots so `own_palette` can
                // install all 14-19 exact skeleton bones in place.
                let roomy_pal: u64 = (0..set.len().min(64))
                    .filter(|&i| allowed & (1 << i) != 0 && native_mesh::drawable_palette_len(set[i]) >= 20)
                    .fold(0u64, |m, i| m | (1 << i));
                let allowed = if roomy_pal != 0 { roomy_pal } else { allowed };
                let best = (0..set.len().min(64))
                    .filter(|&i| allowed & (1 << i) != 0)
                    .max_by_key(|&i| lods.get(i).map(|l| [l.0, l.1, l.2][lv_i]).unwrap_or(0));
                let Some(best) = best else { continue };
                let allowed: u64 = 1 << best;
                let drawables = set.clone();
                set.push(slot);
                set.push(li);
                if self.failed.contains(&set) {
                    continue;
                }
                let atlas_sh = if self.atlas.is_some() { self.atlas_shared(g) } else { None };
                let look = &mut self.looks[li];
                let hosts = native_mesh::NATIVE_HOSTS_MASK.swap(allowed, Relaxed);
                native_mesh::NATIVE_COMP_SLOT.store(slot, Relaxed);
                // The most detailed version that fits this outfit's drawables.
                let mut sw = None;
                let mut used_lv = 0usize;
                // HD starts at the full mesh, MID at the reduced one.
                let first = if slot == 0x30 { 0 } else { 1.min(look.levels.len() - 1) };
                for lv in first..look.levels.len() {
                    used_lv = lv;
                    if atlas_sh.is_some() {
                        look.shared[lv] = atlas_sh;
                    }
                    if look.shared[lv].is_none() {
                        self.tex_seq = self.tex_seq.wrapping_add(1);
                        let name = alloc::format!("viper_npc_{:x}_{}", viper_rt::sys::now_ms() & 0xFFFF_FFFF, self.tex_seq);
                        look.shared[lv] = make_shared(g, &name, look.levels[lv].1.as_ref());
                    }
                    let Some(tex) = look.shared[lv] else { continue };
                    sw = NativePedMeshSwap::install_multi_shared(g, &ped, &look.levels[lv].0, tex);
                    if sw.is_some() {
                        break;
                    }
                }
                native_mesh::NATIVE_COMP_SLOT.store(0x30, Relaxed);
                native_mesh::NATIVE_HOSTS_MASK.store(hosts, Relaxed);
                match sw {
                    Some(sw) => {
                        viper::dlog!(
                            "model-replacement: npc {:#x} (model {:#x}, slot {slot:#x}) -> {} in comps {:?}",
                            sw.ped_ptr,
                            m.hash(),
                            look.name,
                            sw.hosts
                        );
                        for &h in &sw.hosts {
                            if let Some(&d) = drawables.get(h) {
                                self.owned.push((d, li));
                                self.hostinfo.push((d, li, used_lv));
                                if !sw.own_pal_u16.is_empty() && !self.own_pals.iter().any(|x| x.0 == d) {
                                    self.own_pals.push((d, sw.orig_pal_u16.clone(), sw.own_pal_u16.clone()));
                                }
                            }
                        }
                        self.done.push((set, sw));
                    }
                    None => {
                        viper::log!("model-replacement: npc model {:#x} slot {slot:#x}: install failed", m.hash());
                        self.failed.push(set);
                    }
                }
                // One install per few ticks keeps frames short.
                self.cooldown = 20;
                return;
            }
        }
    }

    /// A genuine full-RGB `DiffuseTex` (`0xC8E8C282`) shader group for (character, level),
    /// preferring the player's own proven full-colour HD host group (which already renders our
    /// 2048² shared atlas in full RGB) over spare hidden parts (which can be greyscale hair/beard
    /// shaders).
    fn group_for(&mut self, g: &Game<'_>, me: &viper::Ped<'_>, li: usize, lv: usize, mask: u64) -> Option<(usize, u16, u64)> {
        // Every level (HD, MID, LOW) shares the 2048² atlas when built.
        let atlas = self.atlas.is_some();
        let (li, lv) = if atlas { (usize::MAX, 1) } else { (li, lv) };
        let atlas_rt = if atlas { self.atlas_shared(g) } else { None };
        let rt_for = |looks: &[Look], atlas_rt: Option<SharedTex>| {
            atlas_rt.or_else(|| looks.get(li).and_then(|l| l.shared.get(lv).copied().flatten()))
        };
        let try_bind = |sg: usize, idx: u16, rt: Option<SharedTex>, group_tex: &mut native_mesh::ShaderTextureBackup| -> bool {
            let Some(rt) = rt else { return false };
            if !rt.0.is_ready(g) {
                return false;
            }
            let Some(tp) = native_mesh::resolve_runtime_texture_ptr(g, rt.0) else { return false };
            // Also our flat normal and dull specular maps: the lender's own maps
            // (laid out for its UVs) would wash ours out.
            let aux = |t: Option<viper::textures::RuntimeTexture>| {
                t.filter(|t| t.is_ready(g)).and_then(|t| native_mesh::resolve_runtime_texture_ptr(g, t))
            };
            let b = native_mesh::TextureBindings { diffuse: Some(tp), bump: aux(rt.1[0]), spec: aux(rt.1[1]) };
            native_mesh::bind_shader_group_textures(sg, b, group_tex);
            viper::dlog!(
                "model-replacement: borrowed group {sg:#x} (shader {idx}) -> character {li} level {lv}: {}",
                native_mesh::describe_shader_group(sg)
            );
            true
        };
        if let Some(x) = self.groups.iter_mut().find(|x| x.0 == li && x.1 == lv && layout_compatible(x.5, mask)) {
            if !x.4 {
                x.4 = try_bind(x.2, x.3, rt_for(&self.looks, atlas_rt), &mut self.group_tex);
            }
            return Some((x.2, x.3, x.5));
        }
        let skip: Vec<usize> = self.player.as_ref().filter(|p| p.is_live()).map(|p| p.hosts.clone())?;
        let taken: Vec<usize> = self.groups.iter().map(|x| x.2).collect();
        const IGNORE_TAN: u64 = (1 << 9) | (1 << 10);
        // 1. FIRST preference when atlas is active: Jason's OWN swapped HD host shader group
        //    (e.g. comp 1/2/10/15), which is already proven to render the 2048² atlas in full RGB!
        //    (Spare hidden parts like hair/eyebrows can use a greyscale/tinted shader effect.)
        let player_host_lender = if atlas {
            let set = native_mesh::ped_component_drawables_at(me, 0x30);
            let lods = native_mesh::ped_component_lod_verts(me);
            let mut cands: Vec<(usize, u16, u64, usize, u32)> = Vec::new();
            for &h in &skip {
                let Some(&d) = set.get(h) else { continue };
                if d == 0 || !viper::native_vehicle::is_readable(d + 0x10, 8) {
                    continue;
                }
                let m = viper::native_vehicle::drawable_attr_mask(d);
                if !layout_compatible(m, mask) {
                    continue;
                }
                // Prefer the live per-entry HD shader group (+0x38), falling back to drawable +0x10.
                let sg = native_mesh::ped_entry_addrs(me, h)
                    .into_iter()
                    .next()
                    .map(|e| unsafe { core::ptr::read_unaligned((e + 0x38) as *const usize) })
                    .filter(|&p| p != 0)
                    .unwrap_or_else(|| unsafe { core::ptr::read_unaligned((d + 0x10) as *const usize) });
                if let Some(idx) = native_mesh::sg_diffuse_shader(sg) {
                    let verts = lods.get(h).map(|l| l.2).unwrap_or(0);
                    cands.push((sg, idx, m, h, verts));
                }
            }
            // Pick the largest host component (e.g. comp 10, the 5707-vert pink torso/tutu)
            // so we borrow the exact clothing shader & material visibly proven full-RGB on Jason.
            cands.sort_by(|a, b| b.4.cmp(&a.4));
            let chosen = cands
                .iter()
                .copied()
                .find(|&(_, _, m, _, _)| m == mask)
                .or_else(|| cands.iter().copied().find(|&(_, _, m, _, _)| (m & !IGNORE_TAN) == (mask & !IGNORE_TAN)))
                .or_else(|| cands.first().copied());
            if let Some((sg, idx, m, h, _)) = chosen {
                self.lender_comp = Some(h);
                viper::dlog!("model-replacement: player host lender candidates={cands:x?} -> picked comp {h}");
                Some((sg, idx, m))
            } else {
                None
            }
        } else {
            None
        };
        let found = player_host_lender.or_else(|| {
            let spares = native_mesh::ped_spare_diffuse_groups_masked(me, &skip);
            spares
                .iter()
                .copied()
                .find(|&(sg, _, m)| !taken.contains(&sg) && m == mask)
                .or_else(|| spares.iter().copied().find(|&(sg, _, m)| !taken.contains(&sg) && (m & !IGNORE_TAN) == (mask & !IGNORE_TAN)))
                .or_else(|| spares.iter().copied().find(|&(sg, _, m)| !taken.contains(&sg) && layout_compatible(m, mask)))
        });
        if self.diag % 400 == 20 && found.is_none() {
            viper::dlog!("model-replacement: no player DiffuseTex part matches layout {mask:#x}");
        }
        let (sg, idx, lender) = found?;
        let bound = try_bind(sg, idx, rt_for(&self.looks, atlas_rt), &mut self.group_tex);
        viper::dlog!("model-replacement: RGB lender = player DiffuseTex group {sg:#x} shader {idx} (layout {lender:#x}, bound={bound})");
        self.groups.push((li, lv, sg, idx, bound, lender));
        Some((sg, idx, lender))
    }

    /// Writes the textures of the character each host component of `dh` shows into the ped's
    /// per-component texture table (backed up once; restored when still ours).
    fn set_ped_textures(&mut self, g: &Game<'_>, ped: Option<&viper::Ped<'_>>, set: &[usize], hosts: &[usize]) {
        for &h in hosts {
            let d = set[h];
            let Some(&(_, li, lv)) = self.hostinfo.iter().rev().find(|x| x.0 == d) else { continue };
            let Some(st) = self.looks.get(li).and_then(|l| l.shared.get(lv).copied().flatten()) else { continue };
            let res = |t: Option<viper::textures::RuntimeTexture>| {
                t.filter(|t| t.is_ready(g)).and_then(|t| native_mesh::resolve_runtime_texture_ptr(g, t)).unwrap_or(0)
            };
            let mut diffuse = res(Some(st.0));
            if self.debug_red {
                if self.red_tex.is_none() {
                    let px: Vec<u8> = (0..16).flat_map(|_| [255u8, 0, 0, 255]).collect();
                    self.red_tex = g.create_texture("viper_dbg_red", 4, 4, &px).ok();
                }
                if let Some(r) = self.red_tex.filter(|t| t.is_ready(g)).and_then(|t| native_mesh::resolve_runtime_texture_ptr(g, t)) {
                    diffuse = r;
                }
            }
            if diffuse == 0 || !viper::native_vehicle::is_readable(d + 0x10, 8) {
                continue;
            }
            // Each ped draws with its own copy of the part's shader group, kept in the render
            // data's draw list (`*(render data + 0x30)`, 80 bytes per component: drawable and
            // group for LOW, MID, HD at +0, +24, +48).
            let mut sgs: Vec<usize> = Vec::new();
            if let Some(ped) = ped {
                let rq = |a: usize| -> usize {
                    if viper::native_vehicle::is_readable(a, 8) { unsafe { core::ptr::read_unaligned(a as *const usize) } } else { 0 }
                };
                for r in native_mesh::render_data_ptrs(native_mesh::ped_draw_handler(ped)) {
                    let arr = rq(r + 0x30);
                    if arr == 0 {
                        continue;
                    }
                    if self.list_dumps < 6 {
                        self.list_dumps += 1;
                        let q: Vec<usize> = (0..10).map(|i| rq(arr + h * 80 + i * 8)).collect();
                        let cnt = rq(r + 0x1C) & 0xFFFF_FFFF;
                        // Where does d appear in the list at all?
                        let at: Vec<usize> = (0..cnt.min(48) * 10).filter(|&i| rq(arr + i * 8) == d).map(|i| i * 8).collect();
                        viper::dlog!("model-replacement: draw list r={r:#x} arr={arr:#x} cnt={cnt} comp {h} drawable {d:#x}: {q:x?} found at byte offsets {at:x?}");
                    }
                    for k in 0..3 {
                        let e = arr + h * 80 + k * 24;
                        if rq(e) == d {
                            let sg = rq(e + 8);
                            if sg != 0 && !sgs.contains(&sg) {
                                sgs.push(sg);
                            }
                        }
                    }
                }
            }
            // No per-ped copy: the part draws with its drawable's own group.
            let own = unsafe { core::ptr::read_unaligned((d + 0x10) as *const usize) };
            if own != 0 && !sgs.contains(&own) {
                sgs.push(own);
            }
            for sg in sgs.drain(..) {
                if sg != 0 && !self.tex_map.iter().any(|x| x.0 == sg) {
                    let (bu, sp) = (res(st.1[0]), res(st.1[1]));
                    self.tex_map.push((sg, 0, diffuse, bu, sp));
                    super::ped_tex::apply(sg, diffuse, bu, sp);
                    if self.tex_logged < 8 {
                        self.tex_logged += 1;
                        viper::dlog!("model-replacement: group {sg:#x} (drawable {d:#x}) -> character {li} level {lv} textures");
                    }
                }
            }
        }
    }

    /// Stops every soldier part from using the player's shader groups: clears the per-draw hook
    /// maps first (render thread), then puts back entries and shader indices we changed.
    fn drop_borrowed(&mut self) {
        super::ped_tex::set_sg_map(&[]);
        super::ped_tex::set_mat_lender(0, 0);
        super::ped_tex::set_mat_targets(&[]);
        for (e, off, old, ours) in self.borrowed_entries.drain(..) {
            if viper::native_vehicle::is_readable(e + off, 8)
                && unsafe { core::ptr::read_unaligned((e + off) as *const usize) } == ours
            {
                unsafe { core::ptr::write_unaligned((e + off) as *mut usize, old) };
            }
        }
        for (a, old, ours) in self.meta_patched.drain(..) {
            if viper::native_vehicle::is_readable(a, 8)
                && unsafe { core::ptr::read_unaligned(a as *const [u32; 2]) } == ours
            {
                unsafe { core::ptr::write_unaligned(a as *mut [u32; 2], old) };
            }
        }
        let owned: Vec<usize> = self.owned.iter().map(|&(d, _)| d).collect();
        for (d, _old, idxs) in self.retargeted.drain(..) {
            if !owned.contains(&d) {
                continue;
            }
            for (a, v) in idxs {
                if viper::native_vehicle::is_readable(a, 2) {
                    unsafe { core::ptr::write_unaligned(a as *mut u16, v) };
                }
            }
        }
        self.groups.clear();
        // The bindings were written into the freed group: forget them, never write them back.
        self.group_tex.slots.clear();
        self.lender_comp = None;
    }

    /// Puts back every outfit set that is still resident.
    pub fn restore(&mut self, g: &Game<'_>) {
        // Last installed first: a drawable shared by two sets was backed up the second time with
        // our mesh in it, so the first install's backup (the original) must be written last.
        self.owned.clear();
        for (e, hd, old) in self.forced.drain(..) {
            // Only entries that still hold what we wrote (the ped may be gone and the memory reused).
            if viper::native_vehicle::is_readable(e, 0x40)
                && unsafe { core::ptr::read_unaligned((e + 0x18) as *const usize) } == hd
            {
                for (o, v) in [0x00usize, 0x08, 0x18, 0x20].into_iter().zip(old) {
                    unsafe { core::ptr::write_unaligned((e + o) as *mut usize, v) };
                }
            }
        }
        for (e, off, old, ours) in self.borrowed_entries.drain(..) {
            if viper::native_vehicle::is_readable(e + off, 8)
                && unsafe { core::ptr::read_unaligned((e + off) as *const usize) } == ours
            {
                unsafe { core::ptr::write_unaligned((e + off) as *mut usize, old) };
            }
        }
        for (a, old, ours) in self.meta_patched.drain(..) {
            if viper::native_vehicle::is_readable(a, 8)
                && unsafe { core::ptr::read_unaligned(a as *const [u32; 2]) } == ours
            {
                unsafe { core::ptr::write_unaligned(a as *mut [u32; 2], old) };
            }
        }
        super::ped_tex::set_map(&[]);
        super::ped_tex::set_mat_lender(0, 0);
        super::ped_tex::set_mat_targets(&[]);
        super::ped_tex::set_sg_map(&[]);
        self.lender_comp = None;
        self.own_pals.clear();
        self.palmap_checked.clear();
        for (m, orig) in self.palmap_rewritten.drain(..) {
            if viper::native_vehicle::is_readable(m, orig.len() * 2) {
                for (k, &v) in orig.iter().enumerate() {
                    unsafe { core::ptr::write_unaligned((m + k * 2) as *mut u16, v) };
                }
            }
        }
        for id in self.held.drain(..) {
            viper_rt::engine::dwd_hold(id, false);
        }
        for (a, old, ours) in self.tex_slots.drain(..) {
            if viper::native_vehicle::is_readable(a, 8) && unsafe { core::ptr::read_unaligned(a as *const usize) } == ours {
                unsafe { core::ptr::write_unaligned(a as *mut usize, old) };
            }
        }
        let live_drws: Vec<usize> = self
            .done
            .iter()
            .filter(|(_, sw)| sw.is_live())
            .flat_map(|(key, sw)| sw.hosts.iter().filter_map(|&h| key.get(h).copied()))
            .collect();
        for (d, _old, idxs) in self.retargeted.drain(..) {
            if live_drws.contains(&d) {
                for (a, v) in idxs {
                    if viper::native_vehicle::is_readable(a, 2) {
                        unsafe { core::ptr::write_unaligned(a as *mut u16, v) };
                    }
                }
            }
        }
        self.groups.clear();
        self.group_tex.restore();
        self.hostinfo.clear();
        if let Some(mut sw) = self.player.take() {
            if sw.is_live() {
                sw.forget_textures();
                sw.restore(g);
            }
        }
        self.player_retry = 0;
        for (_, g) in self.hidden.drain(..) {
            native_mesh::restore_ped_components(&g);
        }
        for (_, mut sw) in self.done.drain(..).rev() {
            if sw.is_live() {
                sw.forget_textures();
                sw.restore(g);
            }
        }
        self.failed.clear();
    }
}
