# Model Replacement

Replace any character, NPC or vehicle in GTA VI (F8 menu): swap in-game models (Jason, Lucia,
Mandy, Vickie or any ped/vehicle) with forced outfits, put on a look saved with the Appearance
Menu mod, copy the nearest NPC, and save it to load next time. It replaces the old Character
Swap mod and reads its saved settings.

A [VIper](https://github.com/viper-community/viper) mod. Install it from the mod store in the
VIper launcher.

## Brainrot models pack

"Brainrot Army" and the brainrot entries in the 3D model picker load .glb files from
`<game>\mods\models\`. They are not in the mod download: get `viper-brainrot-models.zip` from
this repo's [releases](https://github.com/viper-mods/mod-model-replacement/releases) and unzip it
into the game folder. VIper made these models from scratch in code (simple shapes, our own
small skeleton, textures baked from their own vertex colours); no game files or third-party
models are in the pack. They are under the same licence as the mod.

## Building

```sh
rustup target add x86_64-pc-windows-msvc
cargo build --release --locked
```

The DLL is `target/x86_64-pc-windows-msvc/release/viper_model_replacement.dll`.

## Ped names

The ped pickers show each character by name where it is known, for example "Chart Bachelor" or
"Winery Staff Casual (woman)". The names are in `src/ped_names.rs`, keyed by the model's 64-bit
hash:

- `NAMED` lists `(hash, game name, kind, label)`, sorted by hash. The game name is `""` when only a
  label is known. Write the label without "(woman)" or "(man)": the picker adds that from the
  model. Keep labels plain ASCII, because search only reads ASCII.
- `UNNAMED` lists models that have only a kind (worker, story character...). A hash must not be in
  both tables.
- `cargo test --lib` checks the order, the kinds and the labels. After adding names, bump the
  version and the changelog as below.

## Releasing

Bump `version` in `Cargo.toml`, add a `## v<version>` section to `CHANGELOG.md`, and merge the
change into `main` through a pull request. GitHub Actions builds and attests the DLL, and the
VIper marketplace publishes it after its checks. See
[docs/mod-repos.md](https://github.com/viper-community/viper/blob/main/docs/mod-repos.md).

Don't edit `.github/` or `CODEOWNERS`: they come from the VIper template.

## License

LGPL-2.1-or-later. See `LICENSE`.

## Credits

- **Anna (𝕯𝖗𝖆𝖞𝖙𝖍𝖎)** (`@draythianna.com`, [Discord](https://discord.com/users/1076323113899409500), [GitHub](https://github.com/Draythianna)) — main maintainer & PR contributor
- **KucaMeow** (`@kucameow`, [Discord](https://discord.com/users/353551976073789441), [GitHub](https://github.com/KucaMeow)) — maintainer & custom-model research
- **namssuh** (`@namssuh`, [Discord](https://discord.com/users/646083118054375424)) — ped model hash names
- **⛥C͛r͛A͛c͛K͛y͛⛥** (`@xdopeenderx`, [Discord](https://discord.com/users/295647858370150400)) — VRChat / VRM avatar request & testing
- **ISO** (`@rellikk777`, [Discord](https://discord.com/users/1064243253009993869)) — Model Changer request
- **PixelViper** — Character Swap (merged into Model Replacement)
