// The VIper speech movie: NPC speech bubbles and the speech subtitle line, for every mod (one mod
// draws them all; see crates/viper/src/speech.rs). VIper calls `root.speech_frame(spec)` whenever
// what is on screen changes, and `root.speech_hide()`.
//
// Kept to what the menu movie already does safely on D3D12: text fields with embedded fonts whose
// size never changes, and filled shapes drawn once. Per frame only x, y, scale, alpha, visible,
// text and text colour change. No graphics.clear(), no text measuring, no autoSize: VIper lays
// the text out and sends the box size. The box is one rounded rectangle drawn once at a fixed size
// and stretched with a 9-slice grid (scale9Grid), so its corners keep their radius at any size. Methods stay small: the game's
// ActionScript verifier refused (error 1014) one method that parsed and placed a whole frame.
//
// Build: ./build.sh (needs Haxe 4); the output speech.gfx is committed.

import flash.display.Shape;
import flash.display.Sprite;
import flash.geom.Rectangle;
import flash.text.Font;
import flash.text.TextField;
import flash.text.TextFormat;
import flash.text.TextFormatAlign;

// Latin-1, dashes, quotes, bullet, ellipsis and the icons in viper::speech::ICONS. Keep in step
// with crates/viper/src/speech/metrics.rs.
@:font("../menu/DejaVuSans.ttf",
	" -~ -ÿ–—‘’“”•…■▲●★☎☠♠♣♥♦♪⚑⚔⚠✉✓✗")
class SpeechFont extends Font {}

@:font("../menu/DejaVuSans-Bold.ttf",
	" -~ -ÿ–—‘’“”•…■▲●★☎☠♠♣♥♦♪⚑⚔⚠✉✓✗")
class SpeechFontBold extends Font {}

class SpeechLine {
	// Must match crates/viper/src/speech/layout.rs (PAD, TEXT_PX, NAME_PX) and render.rs (TAIL).
	static inline var PAD = 10.0;
	static inline var TAIL = 12.0;
	static inline var BG = 0x000000;
	static inline var BG_ALPHA = 0.68;
	// The box's corner radius, and the size it is drawn at (then stretched by its 9-slice grid).
	static inline var RADIUS = 10.0;
	static inline var UNIT = 100.0;
	static inline var TEXT = 0xF2F2F2;

	public var root:Sprite;

	var bg:Sprite;
	var tail:Shape;
	var nameField:TextField;
	var textField:TextField;
	var shown = false;
	var kind = "";
	var w = -1.0;
	var h = -1.0;
	var nameH = -1.0;
	var name:String = null;
	var text:String = null;
	var color = -1;

	public function new(regular:String, bold:String) {
		root = new Sprite();
		root.visible = false;
		bg = new Sprite();
		bg.graphics.beginFill(BG, BG_ALPHA);
		bg.graphics.drawRoundRect(0, 0, UNIT, UNIT, RADIUS * 2, RADIUS * 2);
		bg.graphics.endFill();
		bg.scale9Grid = new Rectangle(RADIUS, RADIUS, UNIT - 2 * RADIUS, UNIT - 2 * RADIUS);
		root.addChild(bg);
		// The bubble's tail: a triangle from under the box to the tip at (0, 0).
		tail = new Shape();
		tail.graphics.beginFill(BG, BG_ALPHA);
		tail.graphics.moveTo(-9, -TAIL);
		tail.graphics.lineTo(9, -TAIL);
		tail.graphics.lineTo(0, 0);
		tail.graphics.lineTo(-9, -TAIL);
		tail.graphics.endFill();
		root.addChild(tail);
		nameField = field(bold, 17);
		textField = field(regular, 20);
		textField.multiline = true;
	}

	function field(font:String, size:Int):TextField {
		var t = new TextField();
		t.embedFonts = true;
		t.selectable = false;
		t.wordWrap = false;
		t.defaultTextFormat = new TextFormat(font, size, TEXT, null, null, null, null, null, TextFormatAlign.LEFT);
		root.addChild(t);
		return t;
	}

	/** A value of row field `s`, clamped to `lo`..`hi` (`lo` when it isn't a number). */
	static function num(s:String, lo:Float, hi:Float):Float {
		var v = Std.parseFloat(s);
		if (!Math.isFinite(v)) return lo;
		return v < lo ? lo : (v > hi ? hi : v);
	}

	/**
	 * Shows one row of `speech_frame` (its fields, split). Kept to few locals and no break or
	 * continue: the game's ActionScript verifier refused a single method doing all of a frame.
	 */
	public function show(f:Array<String>):Bool {
		if (f.length < 11) return false;
		var bw = num(f[6], 0, 4000);
		var bh = num(f[7], 0, 4000);
		if (bw <= 0 || bh <= 0) return false;
		place(f[0], bw, bh, num(f[8], 0, 400));
		if (f[9] != name) {
			name = f[9];
			nameField.text = name;
			nameField.visible = name != "";
		}
		var c = Std.parseInt(f[5]);
		if (c != null && c != color) {
			color = c;
			nameField.textColor = c;
		}
		if (f[10] != text) {
			text = f[10];
			textField.text = text;
		}
		root.x = num(f[1], -10000, 10000);
		root.y = num(f[2], -10000, 10000);
		var sc = num(f[3], 25, 400) / 100;
		root.scaleX = sc;
		root.scaleY = sc;
		root.alpha = num(f[4], 0, 100) / 100;
		if (!shown) {
			root.visible = true;
			shown = true;
		}
		return true;
	}

	/** Lays the box, tail and fields out for a `k` box of `bw` x `bh` (only when that changes). */
	function place(k:String, bw:Float, bh:Float, nh:Float) {
		if (k == kind && bw == w && bh == h && nh == nameH) return;
		kind = k;
		w = bw;
		h = bh;
		nameH = nh;
		var top = (k == "b" ? -TAIL : 0.0) - bh;
		bg.x = -bw / 2;
		bg.y = top;
		// The 9-slice grid needs room for both corners: never smaller than 2 radii.
		bg.scaleX = (bw < 2 * RADIUS ? 2 * RADIUS : bw) / UNIT;
		bg.scaleY = (bh < 2 * RADIUS ? 2 * RADIUS : bh) / UNIT;
		tail.visible = k == "b";
		nameField.x = -bw / 2 + PAD;
		nameField.y = top + PAD;
		nameField.width = bw - 2 * PAD;
		nameField.height = nh + 2;
		textField.x = -bw / 2 + PAD;
		textField.y = top + PAD + nh;
		textField.width = bw - 2 * PAD;
		textField.height = bh - 2 * PAD - nh + 2;
	}

	public function hide() {
		if (shown) {
			root.visible = false;
			shown = false;
		}
	}
}

class SpeechView extends Sprite {
	// viper::speech MAX_BUBBLES + MAX_SUBTITLES.
	static inline var LINES = 10;

	var pool:Array<SpeechLine> = [];
	var used = 0;

	public function new() {
		super();
		Font.registerFont(SpeechFont);
		Font.registerFont(SpeechFontBold);
		var regular = new SpeechFont().fontName;
		var bold = new SpeechFontBold().fontName;
		for (_ in 0...LINES) {
			var l = new SpeechLine(regular, bold);
			pool.push(l);
			addChild(l.root);
		}
	}

	/**
	 * Shows the lines in `spec`: one per row (`\n`), fields by tab: kind (`b` bubble, `s` subtitle),
	 * x, y, scale %, alpha %, name colour, box width, box height, name row height, name, text (its
	 * lines split by `\r`). Returns how many lines are shown.
	 */
	@:keep public function speech_frame(spec:String):Int {
		try {
			return frame(spec);
		} catch (e:flash.errors.Error) {
			var root:Dynamic = flash.Lib.current;
			root.speech_error = "error " + e.errorID;
			return -1;
		}
	}

	function frame(spec:String):Int {
		var rows = spec == null || spec == "" ? [] : spec.split("\n");
		var n = 0;
		var i = 0;
		while (i < rows.length) {
			if (n < LINES && pool[n].show(rows[i].split("\t"))) n++;
			i++;
		}
		var j = n;
		while (j < used) {
			pool[j].hide();
			j++;
		}
		used = n;
		return n;
	}

	@:keep public function speech_hide():Bool {
		speech_frame("");
		return true;
	}
}

/** Entry point: the movie's root is Haxe's boot clip, so the view is added to it. */
class Speech {
	static function main() {
		var root:Dynamic = flash.Lib.current;
		root.speech_stage = 1;
		var v = new SpeechView();
		root.addChild(v);
		root.speech_frame = v.speech_frame;
		root.speech_hide = v.speech_hide;
		root.speech_stage = 2;
		#if viper_preview
		v.speech_frame("b\t700\t500\t100\t100\t15246141\t190\t80\t22\t★ Marco\tKeep your head down.\n"
			+ "b\t1200\t450\t85\t80\t10470378\t150\t54\t0\t\tNice weather today.\n"
			+ "s\t960\t885\t100\t100\t16746496\t420\t80\t22\tDispatcher\tAll units, suspect heading north.");
		#end
	}
}
