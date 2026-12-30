//! Plays a page in the browser of BarLens and reports where its player is.
//! Starting and stopping the browser takes seconds, so all of it runs on a worker thread.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_ABORT, E_FAIL, E_INVALIDARG, HWND};
use windows::Win32::UI::Accessibility::IUIAutomation;
use windows::core::{Error, Result};

use crate::anigamer::Prompt;
use crate::automation::ComApartment;
use crate::browser::{self, Browser, FocusLock};
use crate::clipboard;
use crate::follow::{Change, Follower, Takeover, find_original};
use crate::layout::Rect;
use crate::media::{MediaControl, MediaSession};
use crate::platform::post;
use crate::player::Player;
use crate::sound::BrowserSound;
use crate::tabs::TabId;
use crate::window;
use crate::{anigamer, sites, twitch};

const STEP_INTERVAL: Duration = Duration::from_millis(500);
const COMMAND_DELAY: Duration = Duration::from_millis(200);
const PLAYER_SEARCH_INTERVAL: Duration = Duration::from_secs(2);
const PLAYER_SEARCH_TIMEOUT: Duration = Duration::from_secs(30);
/// How long Twitch may take to play something. A channel that is not live never does.
const TWITCH_START_TIMEOUT: Duration = Duration::from_secs(15);
/// How long 動畫瘋 may take to play something once the user has confirmed the age rating. Without an
/// ad it can wait for 30 seconds first.
const ANIGAMER_START_TIMEOUT: Duration = Duration::from_secs(60);
/// How long Windows' media controls may take to list a video that plays with sound.
const MEDIA_CONTROL_TIMEOUT: Duration = Duration::from_secs(4);

pub enum VideoChoice {
    Link(String),
    Clipboard,
    /// Continue the video in the user's browser and pause it there.
    TakeOver,
    /// Repeat without sound what this tab of the user's browser shows.
    Follow(TabId),
    /// Play nothing, but open the video browser so that the user can sign in and add extensions.
    SetUp,
}

pub struct VideoRequest {
    pub choice: VideoChoice,
    /// `None` uses Brave, or Edge when Brave is not installed.
    pub browser: Option<String>,
    pub is_muted: bool,
}

/// `area` is the part of the client area of `window` that shows the player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoSource {
    pub window: isize,
    pub area: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCommand {
    TogglePlaying,
    ToggleMute,
    /// From 0 to 100.
    SetVolume(u8),
    /// In thousandths of the video.
    Seek(u16),
    /// Presses the button on the page that the user agreed to.
    Answer(Prompt),
}

/// What the buttons for the video show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoControls {
    pub is_playing: bool,
    /// BarLens plays no sound itself while it follows the user's browser.
    pub has_sound: bool,
    /// From 0 to 100, where 0 also means muted. `None` without sound or while it is unknown.
    pub volume: Option<u8>,
    /// In thousandths of the video. `None` for live streams.
    pub progress: Option<u16>,
    /// What the page waits for.
    pub prompt: Option<Prompt>,
}

pub enum VideoEvent {
    Controls(VideoControls),
    Player(VideoSource),
    /// The browser closes, and another one will show the next video.
    Loading,
    FollowingEnded,
    /// The reason, worded for the user.
    Failed(String),
}

pub struct Video {
    /// Dropping it asks the worker to stop.
    commands: Option<Sender<VideoCommand>>,
    /// Disconnected once the video has ended.
    pub events: Receiver<VideoEvent>,
    worker: Option<JoinHandle<()>>,
}

impl Video {
    /// Plays the video after `previous` has closed, and posts `message` to `controller` for every
    /// event and when the video ends.
    pub fn play(
        request: VideoRequest,
        previous: Option<Self>,
        controller: HWND,
        message: u32,
    ) -> Self {
        let (command_sender, commands) = channel();
        let (event_sender, events) = channel();
        let controller = controller.0 as isize;
        let worker = std::thread::spawn(move || {
            drop(previous);
            let report = |event| {
                // The UI thread stops listening before it stops the worker.
                let _ = event_sender.send(event);
                post(HWND(controller as _), message);
            };
            match play(&request, &commands, report) {
                Err(error) if error.code() != E_ABORT => {
                    eprintln!("video stopped: {error}");
                    report(VideoEvent::Failed(error.message()));
                }
                _ => println!("video closed"),
            }
            drop(event_sender);
            post(HWND(controller as _), message);
        });
        Self {
            commands: Some(command_sender),
            events,
            worker: Some(worker),
        }
    }

    /// Asks the browser to close without waiting for it.
    pub fn stop(&mut self) {
        self.commands = None;
    }

    pub fn send(&self, command: VideoCommand) {
        if let Some(commands) = &self.commands {
            // Fails when the video has just ended, which its events report.
            let _ = commands.send(command);
        }
    }

    pub fn is_stopping(&self) -> bool {
        self.commands.is_none()
    }
}

/// Waits for the browser to close, which can take seconds. Without this it could not save its
/// profile, for example a new sign-in.
impl Drop for Video {
    fn drop(&mut self) {
        self.stop();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            eprintln!("the video thread panicked");
        }
    }
}

/// Waits for `duration` and fails with `E_ABORT` when the video should stop.
fn pause(commands: &Receiver<VideoCommand>, duration: Duration) -> Result<()> {
    match commands.recv_timeout(duration) {
        // Commands make no sense before the video is there.
        Ok(_) | Err(RecvTimeoutError::Timeout) => Ok(()),
        Err(RecvTimeoutError::Disconnected) => Err(E_ABORT.into()),
    }
}

/// How the video relates to the one in the user's browser.
enum Relation {
    Independent,
    Takeover(Takeover),
    Following(Follower),
}

fn play(
    request: &VideoRequest,
    commands: &Receiver<VideoCommand>,
    report: impl Fn(VideoEvent),
) -> Result<()> {
    let executable = match &request.browser {
        Some(name) => browser::find(name)?,
        None => browser::find("brave").or_else(|_| browser::find("edge"))?,
    };
    let profile = browser::profile_of(&executable)?;
    let wait = |duration| pause(commands, duration);
    if matches!(request.choice, VideoChoice::SetUp) {
        // An open window with this profile gets the request, so a used profile is fine here.
        let _ = browser::wait_until_unused(&profile, &wait)?;
        browser::command(&executable, &profile)
            .args(["--new-window", "https://www.youtube.com/"])
            .spawn()?;
        return Ok(());
    }
    let apartment = ComApartment::enter()?;
    let automation = apartment.automation()?;
    let media = MediaControl::new()?;
    let (mut link, mut relation) = match &request.choice {
        VideoChoice::Follow(tab) => {
            let (follower, video, position) = Follower::new(&automation, &media, tab)?;
            (
                sites::link_at(&video, position),
                Relation::Following(follower),
            )
        }
        VideoChoice::TakeOver => {
            let original = find_original(&automation, &media)?;
            (
                sites::link_at(&original.video, original.position),
                Relation::Takeover(Takeover::default()),
            )
        }
        VideoChoice::Link(text) => (copied_link(Some(text))?, Relation::Independent),
        VideoChoice::Clipboard | VideoChoice::SetUp => {
            let text = clipboard::text()?;
            (copied_link(text.as_deref())?, Relation::Independent)
        }
    };
    loop {
        // The user's browser already plays the sound of a followed video.
        let is_muted = request.is_muted || matches!(relation, Relation::Following(_));
        // Released once the player is found, because the browser is ready by then.
        let focus_lock = FocusLock::acquire();
        let browser = Browser::start(&executable, &profile, &link, is_muted, &wait)?;
        let player = if twitch::is_player(&link) {
            Player::new_twitch(browser.window, &automation)?
        } else if anigamer::is_player(&link) {
            Player::new_anigamer(browser.window, &automation)?
        } else {
            Player::new(browser.window, &automation)?
        };
        let next = show(
            &browser,
            &player,
            focus_lock,
            &media,
            &mut relation,
            commands,
            &report,
        )?;
        match next {
            Some(next) => {
                report(VideoEvent::Loading);
                link = next;
            }
            None => return Ok(()),
        }
    }
}

fn copied_link(text: Option<&str>) -> Result<String> {
    text.and_then(sites::copied_link).ok_or_else(|| {
        Error::new(
            E_INVALIDARG,
            "找不到 YouTube、Twitch 或動畫瘋的影片網址。請先複製影片網址。",
        )
    })
}

/// Shows the video until another one should be played, and returns the link to that one.
fn show(
    browser: &Browser,
    player: &Player,
    mut focus_lock: Option<FocusLock>,
    media: &MediaControl,
    relation: &mut Relation,
    commands: &Receiver<VideoCommand>,
    report: impl Fn(VideoEvent),
) -> Result<Option<String>> {
    let mut has_played = false;
    let mut is_at_live_edge = false;
    let mut has_sound = false;
    let mut sound = (!browser.is_muted).then(|| BrowserSound::new(browser, media));
    let mut page_volume = None;
    let mut last_controls = None;
    let mut is_mute_checked = false;
    let mut playing_since = None;
    let mut last_prompt = Instant::now();
    let start = Instant::now();
    let mut last = None;
    let mut last_search: Option<Instant> = None;
    while browser.is_open() {
        if last_search.is_none_or(|search| search.elapsed() >= PLAYER_SEARCH_INTERVAL) {
            last_search = Some(Instant::now());
            // Errors are expected while the page loads and when nothing matches yet.
            if let Ok(area) = player.area()
                && area.width() > 0
                && area.height() > 0
                && last != Some(area)
            {
                println!("player at {area:?}");
                report(VideoEvent::Player(VideoSource {
                    window: browser.window.0 as isize,
                    area,
                }));
                last = Some(area);
                drop(focus_lock.take());
            }
            // Signed-in users can get a live stream from its beginning. Once is enough, because
            // the user may fall behind on purpose later.
            if last.is_some() && !is_at_live_edge && is_own_video_live(media) {
                // The button is missing until the page has loaded.
                is_at_live_edge = player.go_to_live_edge().unwrap_or(false);
            }
            page_volume = player.volume().ok();
            // YouTube remembers that the last video was muted. A video that starts without sound
            // is missing from Windows' media controls, so BarLens could not control it.
            if !has_sound
                && !browser.is_muted
                && let Some(current) = page_volume
            {
                has_sound = true;
                if current == 0 {
                    if let Err(error) = player.toggle_mute() {
                        eprintln!("cannot turn the sound on: {error}");
                    }
                    page_volume = None;
                    last_search = None;
                }
            }
        }
        // Errors are expected while a page loads.
        let page = player.anigamer_page().ok().flatten();
        if let Some(sound) = &mut sound {
            sound.set_ad(page.is_some_and(|page| page.is_ad));
            if let Err(error) = sound.update() {
                eprintln!("cannot adjust the volume: {error}");
            }
        }
        if let Some(page) = page {
            if page.prompt.is_some() {
                last_prompt = Instant::now();
            }
            if !page.is_playing || page.is_ad {
                playing_since = None;
            } else if playing_since.is_none() {
                playing_since = Some(Instant::now());
                has_played = true;
            }
            if !has_played && last_prompt.elapsed() > ANIGAMER_START_TIMEOUT {
                return Err(Error::new(
                    E_FAIL,
                    "動畫瘋沒有開始播放，可能是廣告被擋住了。請從右鍵選單開啟瀏覽器設定，在動畫瘋關閉 Brave Shields 或擋廣告的擴充功能。",
                ));
            }
        }
        // Its page has no player at all while the channel is not live.
        // The followed tab may show such a channel until the user opens another one.
        let is_waiting = player.is_twitch()
            && matches!(&relation, Relation::Following(follower) if follower.has_changed);
        if player.is_twitch()
            && !is_waiting
            && !has_played
            && start.elapsed() > TWITCH_START_TIMEOUT
        {
            return Err(Error::new(
                E_FAIL,
                "Twitch 沒有開始播放。頻道可能沒有開台，或影片無法觀看。",
            ));
        }
        // Without a picture the user could neither see nor close the video.
        if last.is_none() && !is_waiting && start.elapsed() > PLAYER_SEARCH_TIMEOUT {
            return Err(Error::new(E_FAIL, "網頁上找不到影片播放器。"));
        }
        if last.is_some() || is_waiting {
            // A command can fail while a page changes, so the next round tries again.
            match step(relation, player.automation, media, browser.window) {
                Ok(Change::None) => {}
                Ok(Change::Video { video, position }) => {
                    println!("following another video");
                    return Ok(Some(sites::link_at(&video, position)));
                }
                Ok(Change::Closed { position }) => {
                    println!("the followed video was closed");
                    let next = match (&relation, position) {
                        (Relation::Following(follower), Some(position)) => follower
                            .video()
                            .map(|video| sites::link_at(video, position)),
                        _ => None,
                    };
                    *relation = Relation::Independent;
                    report(VideoEvent::FollowingEnded);
                    // Starting again is the only way to turn the sound on.
                    return Ok(next);
                }
                Err(error) => eprintln!("cannot follow the browser: {error}"),
            }
        }
        if last.is_some() {
            let state = controlled_session(relation, media)
                .and_then(|session| session.map(|session| session.state()).transpose());
            let state = state.ok().flatten();
            has_played |= state.is_some();
            if !is_mute_checked
                && playing_since.is_some_and(|since| since.elapsed() > MEDIA_CONTROL_TIMEOUT)
            {
                is_mute_checked = true;
                // Windows leaves out videos that started without sound.
                if state.is_none() {
                    player.assume_muted();
                }
            }
            let controls = VideoControls {
                is_playing: state.is_some_and(|state| state.is_playing),
                has_sound: !browser.is_muted,
                volume: sound
                    .as_ref()
                    .map(|sound| sound.volume(page_volume.unwrap_or(100))),
                progress: state
                    // The user has to watch the ads as the site shows them.
                    .filter(|state| !state.is_live() && !page.is_some_and(|page| page.is_ad))
                    .map(|state| (state.position / state.end * 1000.0).clamp(0.0, 1000.0) as u16),
                prompt: page.and_then(|page| page.prompt),
            };
            if last_controls != Some(controls) {
                last_controls = Some(controls);
                report(VideoEvent::Controls(controls));
            }
        }
        match commands.recv_timeout(STEP_INTERVAL) {
            Ok(command) => {
                let mut next = Some(command);
                let mut needs_page = false;
                // The wheel sends many at once.
                while let Some(command) = next {
                    let outcome = match (command, &mut sound) {
                        (VideoCommand::SetVolume(volume), Some(sound)) => {
                            let outcome = sound.set_volume(volume);
                            needs_page |= player.needs_loudest();
                            outcome.and_then(|()| player.set_loudest())
                        }
                        // Nothing else turns on the sound of the page.
                        (VideoCommand::ToggleMute, Some(_)) if page_volume == Some(0) => {
                            needs_page = true;
                            player.toggle_mute()
                        }
                        (VideoCommand::ToggleMute, Some(sound)) => sound.toggle_mute(),
                        _ => {
                            needs_page = true;
                            execute(command, player, relation, media)
                        }
                    };
                    if let Err(error) = outcome {
                        eprintln!("cannot control the video: {error}");
                    }
                    next = commands.try_recv().ok();
                }
                if !needs_page {
                    continue;
                }
                // The page needs a moment before it reports the new state. Not `pause`, which would
                // lose the next command.
                std::thread::sleep(COMMAND_DELAY);
                last_search = None;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(E_ABORT.into()),
        }
    }
    Err(Error::new(E_FAIL, "影片瀏覽器已被關閉。"))
}

/// A followed video repeats what the user's browser does, so that one has to be paused.
fn controlled_session(relation: &Relation, media: &MediaControl) -> Result<Option<MediaSession>> {
    match relation {
        Relation::Following(_) => media.user_session(),
        _ => media.own_session(),
    }
}

fn execute(
    command: VideoCommand,
    player: &Player,
    relation: &Relation,
    media: &MediaControl,
) -> Result<()> {
    match command {
        VideoCommand::TogglePlaying => {
            let session = controlled_session(relation, media)?
                .ok_or_else(|| Error::new(E_FAIL, "nothing is playing"))?;
            session.set_playing(!session.state()?.is_playing)
        }
        // The user's browser plays the sound of a followed video.
        VideoCommand::ToggleMute | VideoCommand::SetVolume(_) => Ok(()),
        VideoCommand::Answer(prompt) => player.answer(prompt),
        VideoCommand::Seek(progress) => {
            let session = controlled_session(relation, media)?
                .ok_or_else(|| Error::new(E_FAIL, "nothing is playing"))?;
            session.seek(session.state()?.end * f64::from(progress) / 1000.0)
        }
    }
}

fn is_own_video_live(media: &MediaControl) -> bool {
    matches!(media.own_session(), Ok(Some(own)) if own.state().is_ok_and(|state| state.is_live()))
}

fn step(
    relation: &mut Relation,
    automation: &IUIAutomation,
    media: &MediaControl,
    window: HWND,
) -> Result<Change> {
    match relation {
        Relation::Independent => {}
        Relation::Takeover(takeover) => {
            if takeover.step(media)? {
                println!("took over the browser's video");
                *relation = Relation::Independent;
            }
        }
        Relation::Following(follower) => {
            return follower.step(automation, media, &window::title(window));
        }
    }
    Ok(Change::None)
}
