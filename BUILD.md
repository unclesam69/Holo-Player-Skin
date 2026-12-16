# Building Holo Player Skin 1.0.0 beta

Windows x64. Tested with stable Rust 1.98.0, the MSVC target, Git, the Visual Studio 2022 C++ build tools and Windows SDK. Use an x64 developer command prompt. Run each block from the unpacked release directory. Cargo retrieves the locked dependencies if needed.

## Mod

The source tree includes the modified [Model Replacement](https://github.com/viper-mods/mod-model-replacement) 0.3.22 based on ffcca3582d549251e54060eb5b763c63709986f3 and the required components of [VIper](https://github.com/viper-community/viper) based on b871b44ae27c0c0a2e2ed24bb65849f8659314b4. The SDK workspace is trimmed to the crates needed to rebuild the mod. The installed VIper loader is a separate prerequisite.

    cd source\model
    set "RUSTFLAGS=-C link-arg=/NOENTRY -C link-arg=/NODEFAULTLIB -C link-arg=/DYNAMICBASE --remap-path-prefix=%USERPROFILE%=home"
    cargo +stable build --release --locked
    copy /Y target\x86_64-pc-windows-msvc\release\viper_model_replacement.dll ..\..\mod\
    set RUSTFLAGS=

Changes through 15 December 2026 include player-owned geometry, per-instance texture binding, outfit refresh handling, spring deformation and seated weights. The main files are source/holo-sdk/crates/viper/src/native_mesh.rs and source/model/src/lib.rs. The production build omits gameplay test drivers. The mod and SDK retain their respective LGPL-2.1-or-later and GPL-3.0-or-later notices and licenses in their source directories. The combined release uses GPL-3.0-or-later terms for the linked program.

## Runtime

The included source/vodka/upstream.zip is a source snapshot of [Vodka RDNA](https://github.com/VGLALALA/vodka-rdna) v1.4.0 at 8be93df575c385c52f2b46c65fb43e04980f4891. The accompanying patch adds HoloSubmitV1 and HoloRefreshV1 and the renderer integration. The latter refreshes player-owned geometry. Changes through 15 December 2026. See source/vodka/LICENSE for GPL-3.0-or-later.

    mkdir host-build
    tar -xf source\vodka\upstream.zip -C host-build
    cd host-build
    git apply --ignore-space-change ..\source\vodka\rider.patch
    set "RUSTFLAGS=--remap-path-prefix=%USERPROFILE%=home"
    set CARGO_PROFILE_RELEASE_LTO=off
    set CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
    cargo +stable build --release --locked -p larp
    copy /Y target\release\vodka.exe ..\runtime\

Build outside personal folders if distributing. Native C code can embed absolute source paths. Use a fresh extraction when installing a changed build. See THIRD-PARTY.txt, the bundled D3D12MA notices and the DejaVu license under source/holo-sdk/crates/viper/menu.

## Local model conversion

The Python utilities use the pinned packages in converter/requirements.txt. The PMX parser accepts only the expected original file by SHA-256. It reconstructs the vertex streams and UV atlas locally. The delta contains rig and geometry changes relative to that exact model. Building a different character requires new rigging, layout and vertex masks.

    py -3.13 converter\build.py "path\to\Holo PantsVer (Original Size).pmx" local\models

The maintainer utility converter/export_delta.py regenerates the delta from the matching original PMX and an existing permitted finished GLB. The original PMX, texture folder and converted character files are external inputs. The character and visual materials are outside the software licenses.
