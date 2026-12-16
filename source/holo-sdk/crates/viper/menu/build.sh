#!/usr/bin/env sh
# Rebuilds menu.swf from Menu.hx (needs Haxe 4). The result is committed, so building VIper itself
# doesn't need Haxe. Uncompressed (FWS), AS3, 1920x1080, fonts embedded (DejaVu Sans, see
# DejaVu-LICENSE).
set -eu
cd "$(dirname "$0")"
# MenuBuild gives the root clip the two fields VIper calls (Haxe's root class is sealed otherwise).
haxe -cp . -main Menu -swf menu.swf -swf-version 10 -D swf-header=1920:1080:30:000000 -D no-swf-compress \
  -D swf-script-timeout=5 --macro 'addGlobalMetadata("flash.Boot", "@:build(MenuBuild.rootFields())", false)' "$@"
# The game only loads real GFX files (see swf2gfx.py); menu.swf stays for previews in SWF players.
python3 -I swf2gfx.py menu.swf menu.gfx
printf 'menu.gfx: %s bytes, header %s\n' "$(wc -c < menu.gfx | tr -d ' ')" "$(head -c 3 menu.gfx)"
