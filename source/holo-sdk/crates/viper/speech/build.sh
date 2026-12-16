#!/usr/bin/env sh
# Rebuilds speech.gfx from Speech.hx (needs Haxe 4 + python3). The result is committed, so building
# VIper itself doesn't need Haxe. Uncompressed AS3, 1920x1080, DejaVu Sans embedded (see
# ../menu/DejaVu-LICENSE). Preview with sample lines: ./build.sh -D viper_preview, then open
# speech.swf in any SWF player (the .swf is not kept otherwise).
set -eu
cd "$(dirname "$0")"
haxe -cp . -main Speech -swf speech.swf -swf-version 10 -D swf-header=1920:1080:30:000000 -D no-swf-compress \
  -D swf-script-timeout=5 --macro 'addGlobalMetadata("flash.Boot", "@:build(SpeechBuild.rootFields())", false)' "$@"
python3 -I ../menu/swf2gfx.py speech.swf speech.gfx
case " $* " in *viper_preview*) ;; *) rm -f speech.swf ;; esac
printf 'speech.gfx: %s bytes, header %s\n' "$(wc -c < speech.gfx | tr -d ' ')" "$(head -c 3 speech.gfx)"
