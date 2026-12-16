import haxe.macro.Context;
import haxe.macro.Expr;

/** Gives the movie's root (Haxe's boot clip) the fields VIper calls: `speech_frame`, `speech_hide`; `speech_stage` (2 once the movie is set up) and `speech_error` (the last error) for the log. */
class SpeechBuild {
	public static macro function rootFields():Array<Field> {
		var fields = Context.getBuildFields();
		for (name in ["speech_frame", "speech_hide", "speech_stage", "speech_error"])
			fields.push({name: name, access: [APublic], kind: FVar(macro :Dynamic), pos: Context.currentPos()});
		return fields;
	}
}
