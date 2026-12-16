# Holo Player Skin 1.0.0 beta

Play as Holo in place of Lucia in GTA VI story mode on Vodka RDNA. The skin follows the player's animations, including finger movements, with spring motion for the hair and tail.

[**Download the beta ZIP**](https://github.com/unclesam69/Holo-Player-Skin/releases/download/v1.0.0-beta.1/Holo-Player-Skin-1.0.0-beta.1.zip) | [Player replacement source](source/model/src/lib.rs) | [Mesh and animation code](source/holo-sdk/crates/viper/src/native_mesh.rs) | [Build instructions](BUILD.md)

![Holo in daylight](gallery/daylight.png)

## Before you start

- Windows x64, hardware ray tracing and an existing working Vodka RDNA 1.4.0 installation with its shader-replace, D3D12 and fsr folders and SDL3.dll. Keep this installation.
- Your own GTA VI Xbox 1.0.2.1 installation. Setup checks the exact game executable and VIper binaries. Other builds can have different skeleton and memory layouts.
- VIper 0.3.9 with viper_asi.dll and viper_core.dll. Use [VIper 0.3.9](https://github.com/viper-community/viper/releases/tag/v0.3.9) if you need the loader.
- [Get the Holo MMD model on DeviantArt](https://www.deviantart.com/stash/0y42ho2bbr5) by llske7chll and Aceyoen. Extract the archive and select **Holo PantsVer (Original Size).pmx** in Setup. Keep the matching **tex** folder beside it. The MMD Size variant has a different layout. No PMX, complete character mesh, character textures, saves, or game executable are in this package.
- 64-bit Python 3.13 with the Windows py launcher. Setup asks to install NumPy 2.4.6 and Pillow 12.2.0 from PyPI into a private environment. Internet access is needed for that step. No Python packages are needed at play time.
- Back up your story saves. This is a beta. Run only in offline story mode.

## Install once

1. Close the game. Extract the entire ZIP into a short, writable folder such as D:\Mods\HoloPlayerSkin. Keep it separate from Vodka and the game. Do not run scripts inside the ZIP.
2. Double-click **Setup.cmd**. Pick game_scarlett_master.exe, then your working vodka.exe. If prompted, locate the two VIper DLLs.
3. Select the Original Size PMX. Approve the Python package install if needed. Setup verifies the model and creates Holo.glb and Holo.tex locally.
4. Double-click **Play Holo.cmd**. Keep the console open until the game closes. Use this launcher each time you want Holo. You can create a desktop shortcut to it.

## What changes

Setup places the runtime and the enabled player mod in local. It copies dependency files from your existing installation. The included custom Vodka build supports per-frame geometry refreshes. A standalone copy of the DLL on a stock runtime may leave the hair and tail frozen.

Play Holo uses the standard Vodka RDNA data and cache folders under AppData. It starts the game at 1080p, 30 fps with hardware ray tracing enabled and frame generation disabled. These overrides apply only to this process. The game can autosave normally.

For the session the launcher stages three files under the game's mods directory, models/Holo.glb, models/Holo.tex and viper_model_replacement.toml. Existing differing files are backed up under local/backup-* and restored on exit. Avoid editing these files or using another replacement mod during play. Logs may be written by VIper.

## Recovery and removal

If interrupted, close Vodka and run **Restore.cmd** from the same folder. If a file changed unexpectedly, recovery stops to avoid overwriting edits. Preserve the changed file elsewhere, compare the recorded paths in local/pending.json against the corresponding local/backup-* folder, and restore that file from backup. A blank old hash means it was absent before play. Rerun Restore.cmd. Keep local until recovery is complete.

To uninstall, close the game, run Restore.cmd and then remove the extracted folder. Normal Vodka shortcuts are unchanged. Never upload the local directory. It contains paths, personal model data and backups.

## Known limits

Hands may miss high handlebars. Hair and tail can intersect seats and clothing in extreme poses. Two-wheel detection may also activate on bicycles. Some unusual outfits, cutscenes and long sessions remain untested. If the model fails to load, check the exact versions, keep the matching tex folder, and launch with Play Holo.cmd. Report the first error and your build versions. Redact personal paths from logs.

![Hair and tail in motion](gallery/motion.png)
![Motorcycle posture](gallery/riding.png)

![Holo at the convenience store counter](gallery/store-counter.jpg)
![Holo using the carry animation](gallery/store-carry.jpg)
![Holo on a motorcycle at night](gallery/motorcycle-night.jpg)

## Credits and source

Character and original model credited to SpicyTails in the PMX. [llske7chll](https://www.deviantart.com/llske7chll) provided the MMD conversion and Aceyoen rigged it. This project is unofficial. Code licenses do not grant rights to the character or model. Obtain and use the source assets with permission.

See [BUILD.md](BUILD.md) for upstream versions, source, build instructions and licenses. The release includes modified VIper Model Replacement, SDK components and Vodka RDNA. The converter reads local inputs. It does not upload them.

