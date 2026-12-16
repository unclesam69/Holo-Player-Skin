//! Scaleform movies: a mod's own movie (an AS3 SWF/GFX it carries) or one of the game's movies, shown
//! through the game's UI. The game advances and draws a shown movie every frame by itself; the mod
//! calls into its ActionScript when something changes.
//!
//! ```ignore
//! static TIMER: &[u8] = include_bytes!("timer.gfx");
//! let movie = Rc::new(RefCell::new(None::<viper::Movie>));
//! m.action("timer", Key::F9, move |g| {
//!     let mut slot = movie.borrow_mut();
//!     let mv = match slot.as_mut() {
//!         Some(mv) => mv,
//!         None => slot.insert(g.load_movie(TIMER)?),
//!     };
//!     mv.show(g)?; // NotReady until the movie has run its first frame: try again later
//!     mv.call(g, "root.start", &[MovieArg::Int(60)])?;
//!     Ok(())
//! });
//! ```
//!
//! Paths start at the movie's root: `"root.myFunction"`, `"root.label.text"`. Movies are AS3.

use viper_rt::link;
use viper_rt::ui;

use crate::{Error, Game, Result};

pub use viper_rt::ui::{Arg as MovieArg, GameMovie, Out as MovieValue};

/// A movie loaded into the game's UI. Keep it across actions; every call takes the action's
/// [`Game`], so it only ever runs inside the hook. Dropping it leaves the movie loaded (and on
/// screen if shown); [`Movie::release`] unloads it.
pub struct Movie {
    inner: ui::Movie,
}

fn err(e: ui::CallError) -> Error {
    match e {
        ui::CallError::NotReady => Error::NotReady,
        ui::CallError::NotAs3 => Error::Unsupported("the movie isn't an ActionScript 3 movie"),
        ui::CallError::BadPath => Error::InvalidArgument("path with a NUL"),
        ui::CallError::Failed => Error::Failed("the movie has no such function or variable"),
    }
}

impl Game<'_> {
    /// Loads a mod's own movie: `bytes` is an uncompressed AS3 GFX or SWF (`FWS`/`GFX`). It starts
    /// hidden; [`Movie::show`] puts it on screen, over the game's HUD.
    pub fn load_movie(&self, bytes: &'static [u8]) -> Result<Movie> {
        if bytes.len() < 8 || !matches!(&bytes[..3], b"FWS" | b"GFX") {
            return Err(Error::InvalidArgument("not a SWF/GFX movie"));
        }
        let (slot, _) = link::slot();
        // SAFETY: inside the hook (we have a `Game`).
        unsafe { ui::Movie::load_bytes(bytes, slot) }
            .map(|inner| Movie { inner })
            .map_err(Error::Refused)
    }

    /// How many movie scenes this mod's slot has in the game now, its own and any a previous copy
    /// left (diagnostics: a count that grows with every hot reload is a leak).
    pub fn movie_scene_count(&self) -> u32 {
        let (slot, _) = link::slot();
        // SAFETY: inside the hook (we have a `Game`).
        unsafe { ui::movie_scenes(slot) }
    }

    /// Requests one of the game's own movies by its name in the game's data. The game streams it in;
    /// it starts hidden and is ready a few frames later ([`Movie::ready`]).
    pub fn request_movie(&self, name: &str) -> Result<Movie> {
        let (slot, _) = link::slot();
        // SAFETY: inside the hook.
        unsafe { ui::Movie::request(name, slot) }
            .map(|inner| Movie { inner })
            .map_err(Error::Refused)
    }

    /// [`Game::request_movie`] by the movie's 32-bit name hash.
    pub fn request_movie_hash(&self, hash: u32) -> Result<Movie> {
        let (slot, _) = link::slot();
        // SAFETY: inside the hook.
        unsafe { ui::Movie::request_hash(hash, slot) }
            .map(|inner| Movie { inner })
            .map_err(Error::Refused)
    }
}

impl Game<'_> {
    /// The game's own movies on screen now (its HUD and the like), in draw order.
    pub fn game_movies(&self) -> alloc::vec::Vec<GameMovie> {
        ui::game_movies()
    }

    /// Takes one of the game's movies off the screen, as the game does when it hides that part of
    /// its UI. The game may show it again by itself (when that part of its UI comes back).
    pub fn hide_game_movie(&self, movie: &GameMovie) {
        ui::hide_game_movie(movie);
    }

    /// Puts one of the game's movies back on screen (no change if it is there already).
    pub fn show_game_movie(&self, movie: &GameMovie) -> Result<()> {
        if ui::show_game_movie(movie) {
            Ok(())
        } else {
            Err(Error::EntityGone)
        }
    }

    /// Reads an ActionScript variable of one of the game's movies (`"root.visible"`, `"root.alpha"`).
    pub fn game_movie_get(&self, movie: &GameMovie, path: &str) -> Result<MovieValue> {
        ui::game_movie_get(movie, path).map_err(err)
    }

    /// Sets an ActionScript variable of one of the game's movies (`"root.alpha"`, `MovieArg::Num(0.5)`).
    pub fn game_movie_set(&self, movie: &GameMovie, path: &str, value: MovieArg<'_>) -> Result<()> {
        ui::game_movie_set(movie, path, value).map_err(err)
    }
}

impl Movie {
    /// Whether the movie has run its first frame (it can be shown and called).
    pub fn ready(&self, _g: &Game<'_>) -> bool {
        self.inner.ready()
    }

    /// Puts the movie on screen, full screen over the game's HUD. [`Error::NotReady`] until it has
    /// run its first frame.
    pub fn show(&mut self, _g: &Game<'_>) -> Result<()> {
        if !self.inner.ready() {
            return Err(Error::NotReady);
        }
        self.inner.show().map_err(Error::Refused)
    }

    /// Takes it off the screen; it stays loaded and keeps running.
    pub fn hide(&mut self, _g: &Game<'_>) {
        self.inner.hide();
    }

    /// Whether it is on screen.
    pub fn is_shown(&self) -> bool {
        self.inner.on_screen()
    }

    /// Calls the ActionScript function at `path` (`"root.setTime"`) with `args` and returns its
    /// result ([`MovieValue::Undefined`] for a function that returns nothing).
    pub fn call(&self, _g: &Game<'_>, path: &str, args: &[MovieArg<'_>]) -> Result<MovieValue> {
        self.inner.call(path, args).map_err(err)
    }

    /// Reads an ActionScript variable (`"root.score"`, `"root.label.text"`).
    pub fn get(&self, _g: &Game<'_>, path: &str) -> Result<MovieValue> {
        self.inner.get(path).map_err(err)
    }

    /// Sets an ActionScript variable.
    pub fn set(&self, _g: &Game<'_>, path: &str, value: MovieArg<'_>) -> Result<()> {
        self.inner.set(path, value).map_err(err)
    }

    /// Whether [`Game::load_movie`] took this movie over from the previous copy of the mod (a hot
    /// reload parks a mod's movies for the next copy instead of unloading them).
    pub fn adopted(&self) -> bool {
        self.inner.adopted()
    }

    /// The movie's 32-bit name hash.
    pub fn name_hash(&self) -> u32 {
        self.inner.name_hash()
    }

    /// Takes the movie off the screen at once and unloads it over the next couple of seconds (the
    /// game may still be drawing it for a frame). While a hot-reload host replaces the mod (in an
    /// `on_unload` hook) the movie is parked instead: it stays loaded, hidden, and the new copy's
    /// [`Game::load_movie`] of the same bytes takes it over.
    pub fn release(self, g: &Game<'_>) {
        if g.unloading() {
            self.inner.park();
        } else {
            g.defer_release(self.inner.release());
        }
    }
}
