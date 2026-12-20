//! The interface.

use std::collections::HashSet;
use std::io::stdout;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Margin, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use ratatui::{DefaultTerminal, Frame};
use serde_json::Value;

use crate::color::{self, Rgb};
use crate::hue::Bridge;
use crate::model::{Change, GroupKind, Home, Look, MIREK_MAX, MIREK_MIN, Scene, Target};
use crate::worker::{Job, Worker};

enum Msg {
    Input(Event),
    Updates(Vec<Value>),
    Reload,
    Loaded(Result<Home>),
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Control {
    Brightness,
    White,
    Hue,
    Saturation,
}

impl Control {
    fn label(self) -> &'static str {
        match self {
            Self::Brightness => "Brightness",
            Self::White => "White tone",
            Self::Hue => "Colour",
            Self::Saturation => "Saturation",
        }
    }

    fn available(look: &Look) -> Vec<Self> {
        let mut list = Vec::new();
        if look.brightness.is_some() {
            list.push(Self::Brightness);
        }
        if look.has_white {
            list.push(Self::White);
        }
        if look.has_color {
            list.extend([Self::Hue, Self::Saturation]);
        }
        list
    }
}

struct Row {
    target: Target,
    name: String,
    indent: bool,
    reachable: bool,
    /// Room or zone whose scenes fit this row.
    group: String,
    /// For rooms: are the lamps hidden?
    folded: Option<bool>,
}

/// What a mouse click at some place means.
#[derive(Clone)]
enum Hit {
    Row(usize),
    Switch(usize),
    Fold(usize),
    /// The small brightness bar in the list.
    Level(usize),
    Power(bool),
    Slider(Control),
    Step(Control, bool),
    Swatch(Swatch),
    Scene(usize),
    /// Same as pressing this key.
    Key(KeyCode),
}

/// A ready-made white tone (mirek) or colour (degrees).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Swatch {
    White(f64),
    Hue(f64),
}

impl Swatch {
    const ALL: [Self; 11] = [
        Self::White(454.0),
        Self::White(333.0),
        Self::White(200.0),
        Self::Hue(0.0),
        Self::Hue(28.0),
        Self::Hue(52.0),
        Self::Hue(120.0),
        Self::Hue(180.0),
        Self::Hue(225.0),
        Self::Hue(270.0),
        Self::Hue(325.0),
    ];

    fn available(look: &Look) -> Vec<Self> {
        let fits = |swatch: &Self| match swatch {
            Self::White(_) => look.has_white,
            Self::Hue(_) => look.has_color,
        };
        Self::ALL.into_iter().filter(fits).collect()
    }

    fn rgb(self) -> Rgb {
        match self {
            Self::White(mirek) => color::mirek_to_rgb(mirek),
            Self::Hue(hue) => color::hs_to_rgb(hue, 1.0),
        }
    }
}

struct App {
    home: Home,
    rows: Vec<Row>,
    selected: usize,
    offset: usize,
    control: Control,
    /// Selected scene while the scene list has the focus.
    scene: Option<usize>,
    /// First visible line of the scene grid, and its width in scenes.
    scene_offset: usize,
    scene_columns: usize,
    /// Rooms whose lamps are hidden.
    folded: HashSet<String>,
    swatch: Option<usize>,
    pointer: Option<Position>,
    help: bool,
    message: Option<String>,
    /// Hue and saturation as last set; xy alone loses the hue near white.
    last_hs: Option<(Target, f64, f64)>,
    dragging: Option<(Control, Rect)>,
    hits: Vec<(Rect, Hit)>,
    outbox: Vec<Job>,
    quit: bool,
}

/// Wait this long after the last own change before trusting reports again.
const SETTLE: Duration = Duration::from_millis(1500);
const SETTLE_SCENE: Duration = Duration::from_millis(600);

pub fn run(bridge: Arc<dyn Bridge>, home: Home) -> Result<()> {
    let (tx, rx) = channel();
    spawn_input(tx.clone());
    spawn_listener(bridge.clone(), tx.clone());
    let errors = tx.clone();
    let worker = Worker::start(bridge.clone(), move |e| drop(errors.send(Msg::Error(e))));

    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(stdout(), DisableMouseCapture);
        previous(info);
    }));
    let mut terminal = ratatui::try_init()?;
    let _ = execute!(stdout(), EnableMouseCapture);
    let result = event_loop(&mut terminal, App::new(home), &bridge, &worker, &tx, &rx);
    let _ = execute!(stdout(), DisableMouseCapture);
    ratatui::restore();
    result
}

fn spawn_input(tx: Sender<Msg>) {
    std::thread::spawn(move || {
        while let Ok(event) = event::read() {
            if tx.send(Msg::Input(event)).is_err() {
                break;
            }
        }
    });
}

fn spawn_listener(bridge: Arc<dyn Bridge>, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        loop {
            let _ = bridge.listen(&mut |updates| drop(tx.send(Msg::Updates(updates))));
            // connection ended: catch up, which also reports a real outage
            std::thread::sleep(Duration::from_secs(3));
            if tx.send(Msg::Reload).is_err() {
                break;
            }
        }
    });
}

fn reload(bridge: &Arc<dyn Bridge>, tx: &Sender<Msg>) {
    let (bridge, tx) = (bridge.clone(), tx.clone());
    std::thread::spawn(move || drop(tx.send(Msg::Loaded(bridge.home()))));
}

fn event_loop(
    terminal: &mut DefaultTerminal,
    mut app: App,
    bridge: &Arc<dyn Bridge>,
    worker: &Worker,
    tx: &Sender<Msg>,
    rx: &Receiver<Msg>,
) -> Result<()> {
    let mut settle_at: Option<Instant> = None;
    while !app.quit {
        terminal.draw(|frame| app.draw(frame))?;
        let first = match settle_at {
            None => rx.recv()?,
            Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(msg) => msg,
                Err(RecvTimeoutError::Timeout) => {
                    settle_at = None;
                    Msg::Reload
                }
                Err(e) => return Err(e.into()),
            },
        };
        // handle everything that is waiting, then draw once
        for msg in std::iter::once(first).chain(rx.try_iter()) {
            match msg {
                Msg::Input(event) => app.input(&event),
                Msg::Updates(updates) if settle_at.is_none() => {
                    // apply all of them, even after one that needs a reload
                    let unknown = updates.iter().filter(|u| !app.home.patch(u)).count();
                    if unknown > 0 {
                        reload(bridge, tx);
                    }
                }
                Msg::Updates(_) => {} // echo of our own change, a reload follows
                Msg::Reload => reload(bridge, tx),
                Msg::Loaded(Ok(home)) if settle_at.is_none() => {
                    app.replace_home(home);
                    app.message = None;
                }
                Msg::Loaded(Ok(_)) => {}
                Msg::Loaded(Err(error)) => app.message = Some(format!("{error:#}")),
                Msg::Error(error) => app.message = Some(error),
            }
        }
        for job in app.outbox.drain(..) {
            let settle = match job {
                Job::Change(..) => SETTLE,
                Job::Scene(_) => SETTLE_SCENE,
            };
            settle_at = Some(Instant::now() + settle);
            worker.send(job);
        }
    }
    Ok(())
}

fn rows(home: &Home, folded: &HashSet<String>) -> Vec<Row> {
    let mut rows = Vec::new();
    let light_row = |id: &String, group: &str| {
        let light = home.lights.iter().find(|l| l.id == *id)?;
        Some(Row {
            target: Target::Light(id.clone()),
            name: light.name.clone(),
            indent: true,
            reachable: light.reachable,
            group: group.to_owned(),
            folded: None,
        })
    };
    for group in &home.groups {
        let hidden = folded.contains(&group.id);
        rows.push(Row {
            target: Target::Group(group.service.clone()),
            name: group.name.clone(),
            indent: false,
            reachable: true,
            group: group.id.clone(),
            folded: (group.kind == GroupKind::Room).then_some(hidden),
        });
        if group.kind == GroupKind::Room && !hidden {
            rows.extend(
                group
                    .lights
                    .iter()
                    .filter_map(|id| light_row(id, &group.id)),
            );
        }
    }
    let in_room = |id: &String| {
        let mut rooms = home.groups.iter().filter(|g| g.kind == GroupKind::Room);
        rooms.any(|g| g.lights.contains(id))
    };
    for light in home.lights.iter().filter(|l| !in_room(&l.id)) {
        rows.extend(light_row(&light.id, "").map(|row| Row {
            indent: false,
            ..row
        }));
    }
    rows
}

impl App {
    fn new(home: Home) -> Self {
        Self {
            rows: rows(&home, &HashSet::new()),
            home,
            selected: 0,
            offset: 0,
            control: Control::Brightness,
            scene: None,
            scene_offset: 0,
            scene_columns: 1,
            folded: HashSet::new(),
            swatch: None,
            pointer: None,
            help: false,
            message: None,
            last_hs: None,
            dragging: None,
            hits: Vec::new(),
            outbox: Vec::new(),
            quit: false,
        }
    }

    fn replace_home(&mut self, home: Home) {
        let selected = self.rows.get(self.selected).map(|r| r.target.clone());
        self.rows = rows(&home, &self.folded);
        self.home = home;
        let same = self
            .rows
            .iter()
            .position(|r| Some(&r.target) == selected.as_ref());
        self.select(same.unwrap_or(self.selected));
    }

    fn look(&self, row: usize) -> Look {
        let look = self.rows.get(row).and_then(|row| match &row.target {
            Target::Light(id) => Some(&self.home.lights.iter().find(|l| l.id == *id)?.look),
            Target::Group(id) => Some(&self.home.groups.iter().find(|g| g.service == *id)?.look),
        });
        look.cloned().unwrap_or_default()
    }

    fn scenes(&self) -> Vec<Scene> {
        let Some(row) = self.rows.get(self.selected) else {
            return Vec::new();
        };
        let scenes = self.home.scenes.iter();
        scenes.filter(|s| s.group == row.group).cloned().collect()
    }

    fn select(&mut self, row: usize) {
        let row = row.min(self.rows.len().saturating_sub(1));
        if row != self.selected {
            self.scene = None;
            self.scene_offset = 0;
            self.swatch = None;
        }
        self.selected = row;
        let scenes = self.scenes().len();
        self.scene = self.scene.filter(|_| scenes > 0).map(|s| s.min(scenes - 1));
        let available = Control::available(&self.look(row));
        if !available.contains(&self.control) {
            self.control = Control::Brightness;
        }
    }

    fn change(&mut self, row: usize, change: Change) {
        let Some(target) = self.rows.get(row).map(|r| r.target.clone()) else {
            return;
        };
        self.message = None;
        self.home.apply(&target, &change);
        self.outbox.push(Job::Change(target, change));
    }

    fn toggle(&mut self, row: usize) {
        let on = !self.look(row).on;
        self.change(row, Change::on(on));
    }

    /// Hide or show the lamps of the room this row belongs to.
    fn fold(&mut self, row: usize) {
        let Some(room) = self.rows.get(row).map(|r| r.group.clone()) else {
            return;
        };
        let is_room = |r: &Row| r.folded.is_some() && r.group == room;
        if !self.rows.iter().any(is_room) {
            return;
        }
        let selected = self.rows.get(self.selected).map(|r| r.target.clone());
        if !self.folded.remove(&room) {
            self.folded.insert(room.clone());
        }
        self.rows = rows(&self.home, &self.folded);
        let same = |r: &Row| Some(&r.target) == selected.as_ref();
        let at = self.rows.iter().position(same);
        // the selected lamp is hidden now: go to its room
        let at = at.or_else(|| self.rows.iter().position(is_room));
        self.select(at.unwrap_or(0));
    }

    fn use_swatch(&mut self, swatch: Swatch) {
        let available = Swatch::available(&self.look(self.selected));
        self.swatch = available.iter().position(|s| *s == swatch);
        let mut change = Change::on(true);
        match swatch {
            Swatch::White(mirek) => change.mirek = Some(mirek),
            Swatch::Hue(hue) => {
                change.xy = Some(color::rgb_to_xy(swatch.rgb()));
                if let Some(row) = self.rows.get(self.selected) {
                    self.last_hs = Some((row.target.clone(), hue, 1.0));
                }
            }
        }
        self.change(self.selected, change);
    }

    fn next_swatch(&mut self, back: bool) {
        let list = Swatch::available(&self.look(self.selected));
        let last = list.len().saturating_sub(1);
        let next = match (self.swatch, back) {
            (None, false) => 0,
            (None, true) => last,
            (Some(at), false) => (at + 1) % list.len().max(1),
            (Some(at), true) => at.checked_sub(1).unwrap_or(last),
        };
        if let Some(swatch) = list.get(next) {
            self.use_swatch(*swatch);
        }
    }

    fn hs(&self, look: &Look) -> (f64, f64) {
        let now = match (look.xy, look.mirek) {
            (Some(xy), None) => color::xy_to_rgb(xy),
            _ => return self.remembered_hs(None).unwrap_or((0.0, 0.0)),
        };
        self.remembered_hs(Some(now))
            .unwrap_or_else(|| color::rgb_to_hs(now))
    }

    /// The last set values, if they belong to this row and still match.
    fn remembered_hs(&self, now: Option<Rgb>) -> Option<(f64, f64)> {
        let (target, hue, saturation) = self.last_hs.as_ref()?;
        if *target != self.rows.get(self.selected)?.target {
            return None;
        }
        let now = now?;
        let was = color::hs_to_rgb(*hue, *saturation);
        let near = |a: u8, b: u8| a.abs_diff(b) <= 6;
        (near(was.0, now.0) && near(was.1, now.1) && near(was.2, now.2))
            .then_some((*hue, *saturation))
    }

    /// Slider position from 0 to 1; `None` if the value does not apply now.
    fn position(&self, control: Control, look: &Look) -> Option<f64> {
        let colored = look.xy.is_some() && look.mirek.is_none();
        match control {
            Control::Brightness => look.brightness.map(|b| b / 100.0),
            Control::White => look
                .mirek
                .map(|m| ((MIREK_MAX - m) / (MIREK_MAX - MIREK_MIN)).clamp(0.0, 1.0)),
            Control::Hue => colored.then(|| self.hs(look).0 / 360.0),
            Control::Saturation => colored.then(|| self.hs(look).1),
        }
    }

    fn set_position(&mut self, control: Control, position: f64) {
        let position = position.clamp(0.0, 1.0);
        let look = self.look(self.selected);
        let mut change = Change::on(true);
        match control {
            Control::Brightness => change.brightness = Some((position * 100.0).round().max(1.0)),
            Control::White => {
                change.mirek = Some(MIREK_MAX - position * (MIREK_MAX - MIREK_MIN));
            }
            Control::Hue | Control::Saturation => {
                let (mut hue, mut saturation) = self.hs(&look);
                if control == Control::Hue {
                    hue = position * 360.0;
                    if look.mirek.is_some() || saturation < 0.05 {
                        saturation = 1.0; // coming from white: show the colour
                    }
                } else {
                    saturation = position;
                }
                change.xy = Some(color::rgb_to_xy(color::hs_to_rgb(hue, saturation)));
                if let Some(row) = self.rows.get(self.selected) {
                    self.last_hs = Some((row.target.clone(), hue, saturation));
                }
            }
        }
        self.change(self.selected, change);
    }

    fn step(&mut self, control: Control, up: bool, fine: bool) {
        let look = self.look(self.selected);
        if !Control::available(&look).contains(&control) {
            return;
        }
        let now = self.position(control, &look).unwrap_or(0.5);
        let size = if fine { 0.01 } else { 0.05 };
        let next = now + if up { size } else { -size };
        // the colour wheel has no end
        let next = match control {
            Control::Hue => next.rem_euclid(1.0),
            _ => next,
        };
        self.set_position(control, next);
    }

    fn input(&mut self, event: &Event) {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            Event::Mouse(mouse) => self.mouse(mouse),
            _ => {}
        }
    }

    fn key(&mut self, key: &KeyEvent) {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.quit = true;
            return;
        }
        if self.help {
            self.help = false;
            return;
        }
        if let Some(scene) = self.scene {
            let last = self.scenes().len().saturating_sub(1);
            let columns = self.scene_columns;
            match key.code {
                KeyCode::Left | KeyCode::Char('h') => self.scene = Some(scene.saturating_sub(1)),
                KeyCode::Right | KeyCode::Char('l') => self.scene = Some((scene + 1).min(last)),
                KeyCode::Up | KeyCode::Char('k') if scene >= columns => {
                    self.scene = Some(scene - columns);
                }
                KeyCode::Down | KeyCode::Char('j') if scene + columns <= last => {
                    self.scene = Some(scene + columns);
                }
                KeyCode::Enter | KeyCode::Char(' ') => self.recall(scene),
                KeyCode::Esc | KeyCode::Char('s') | KeyCode::Tab => self.scene = None,
                KeyCode::Char('q') => self.quit = true,
                _ => {}
            }
            return;
        }
        let fine = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('?') => self.help = true,
            KeyCode::Up | KeyCode::Char('k') => self.select(self.selected.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.select(self.selected + 1),
            KeyCode::Home => self.select(0),
            KeyCode::End => self.select(usize::MAX),
            KeyCode::Char(' ') | KeyCode::Enter => self.toggle(self.selected),
            KeyCode::Left | KeyCode::Char('h' | 'H') => self.step(self.control, false, fine),
            KeyCode::Right | KeyCode::Char('l' | 'L') => self.step(self.control, true, fine),
            KeyCode::Char('-') => self.step(Control::Brightness, false, false),
            KeyCode::Char('+' | '=') => self.step(Control::Brightness, true, false),
            KeyCode::Char(digit @ '0'..='9') => {
                if self.look(self.selected).brightness.is_some() {
                    let tenth = f64::from(digit as u8 - b'0');
                    let tenth = if tenth == 0.0 { 10.0 } else { tenth };
                    self.set_position(Control::Brightness, tenth / 10.0);
                }
            }
            KeyCode::Tab => self.next_control(1),
            KeyCode::BackTab => self.next_control(-1),
            KeyCode::Char('c') => self.next_swatch(false),
            KeyCode::Char('C') => self.next_swatch(true),
            KeyCode::Char('f') => self.fold(self.selected),
            KeyCode::Char('s') if !self.scenes().is_empty() => self.scene = Some(0),
            KeyCode::Char('a') => {
                let on = self.home.lights.iter().any(|l| l.look.on);
                if self.home.groups.first().map(|g| g.kind) == Some(GroupKind::Home) {
                    self.change(0, Change::on(!on));
                }
            }
            _ => {}
        }
    }

    fn next_control(&mut self, direction: isize) {
        let list = Control::available(&self.look(self.selected));
        if list.is_empty() {
            return;
        }
        let at = list.iter().position(|c| *c == self.control).unwrap_or(0) as isize;
        self.control = list[(at + direction).rem_euclid(list.len() as isize) as usize];
    }

    fn recall(&mut self, index: usize) {
        if let Some(scene) = self.scenes().get(index) {
            self.message = None;
            self.outbox.push(Job::Scene(scene.id.clone()));
        }
    }

    fn mouse(&mut self, mouse: &MouseEvent) {
        let at = Position::new(mouse.column, mouse.row);
        self.pointer = Some(at);
        let hit = self.hits.iter().rev().find(|(area, _)| area.contains(at));
        let hit = hit.cloned();
        match mouse.kind {
            MouseEventKind::Down(_) if self.help => self.help = false,
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((area, hit)) = hit {
                    self.click(area, hit, mouse.column);
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                if let Some((
                    _,
                    Hit::Row(row) | Hit::Switch(row) | Hit::Fold(row) | Hit::Level(row),
                )) = hit
                {
                    self.select(row);
                    self.toggle(row);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => self.drag(mouse.column),
            MouseEventKind::Up(_) => self.dragging = None,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if !self.help => {
                let up = mouse.kind == MouseEventKind::ScrollUp;
                match hit {
                    Some((_, Hit::Slider(control) | Hit::Step(control, _))) => {
                        self.step(control, up, false);
                    }
                    // drawing keeps the offset in range
                    Some((_, Hit::Scene(_))) if up => {
                        self.scene_offset = self.scene_offset.saturating_sub(1);
                    }
                    Some((_, Hit::Scene(_))) => self.scene_offset += 1,
                    Some((_, Hit::Row(_) | Hit::Switch(_) | Hit::Fold(_) | Hit::Level(_))) => {
                        self.select(if up {
                            self.selected.saturating_sub(1)
                        } else {
                            self.selected + 1
                        });
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn click(&mut self, area: Rect, hit: Hit, column: u16) {
        if !matches!(hit, Hit::Scene(_) | Hit::Key(_)) {
            self.scene = None;
        }
        match hit {
            Hit::Row(row) => self.select(row),
            Hit::Switch(row) => {
                self.select(row);
                self.toggle(row);
            }
            Hit::Fold(row) => self.fold(row),
            Hit::Level(row) => {
                self.select(row);
                self.control = Control::Brightness;
                self.dragging = Some((Control::Brightness, area));
                self.drag(column);
            }
            Hit::Power(on) => self.change(self.selected, Change::on(on)),
            Hit::Slider(control) => {
                self.control = control;
                self.dragging = Some((control, area));
                self.drag(column);
            }
            Hit::Step(control, up) => {
                self.control = control;
                self.step(control, up, false);
            }
            Hit::Swatch(swatch) => self.use_swatch(swatch),
            Hit::Scene(index) => self.recall(index),
            Hit::Key(code) => self.key(&KeyEvent::new(code, KeyModifiers::NONE)),
        }
    }

    fn drag(&mut self, column: u16) {
        if let Some((control, area)) = self.dragging {
            let cells = f64::from(area.width.saturating_sub(1).max(1));
            let position = f64::from(column.saturating_sub(area.x)) / cells;
            self.set_position(control, position);
        }
    }

    // ---- drawing ----

    fn draw(&mut self, frame: &mut Frame) {
        self.hits.clear();
        let [header, main, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        let left = (main.width * 9 / 20).clamp(24, 54);
        let [list, detail] =
            Layout::horizontal([Constraint::Length(left), Constraint::Min(10)]).areas(main);
        self.draw_header(frame, header);
        self.draw_list(frame, list);
        self.draw_detail(frame, detail);
        self.draw_footer(frame, footer);
        if self.help {
            draw_help(frame);
        }
    }

    fn hovers(&self, area: Rect) -> bool {
        let free = self.dragging.is_none() && !self.help;
        free && self.pointer.is_some_and(|at| area.contains(at))
    }

    /// A clickable label. `fill` marks the active one.
    fn button(&mut self, frame: &mut Frame, area: Rect, text: &str, fill: Option<Rgb>, hit: Hit) {
        let area = area.intersection(frame.area());
        let style = match fill {
            _ if self.hovers(area) => Style::new().add_modifier(Modifier::REVERSED),
            Some(rgb) => Style::new().bg(paint(rgb)).fg(ink(rgb)).bold(),
            None => Style::new().bg(Color::DarkGray),
        };
        frame.render_widget(
            Paragraph::new(text.to_owned()).centered().style(style),
            area,
        );
        self.hits.push((area, hit));
    }

    fn draw_header(&mut self, frame: &mut Frame, area: Rect) {
        frame.render_widget(Line::from("  HueTui").bold(), area);
        let any_on = self.home.lights.iter().any(|l| l.look.on);
        let all = if any_on { "All off" } else { "All on" };
        let mut right = area.right().saturating_sub(1);
        for (text, key) in [("×", 'q'), ("?", '?'), (all, 'a')] {
            let width = text.chars().count() as u16 + 2;
            let Some(x) = right.checked_sub(width).filter(|x| *x > area.x + 9) else {
                break;
            };
            let spot = Rect::new(x, area.y, width, 1);
            self.button(frame, spot, text, None, Hit::Key(KeyCode::Char(key)));
            right = x.saturating_sub(1);
        }
    }

    fn draw_footer(&mut self, frame: &mut Frame, area: Rect) {
        if let Some(message) = &self.message {
            frame.render_widget(Line::from(format!("  {message}")).red(), area);
            return;
        }
        let key = |c| Some(KeyCode::Char(c));
        let hints: &[(&str, &str, Option<KeyCode>)] = if self.scene.is_some() {
            &[
                ("←↑↓→", "scene", None),
                ("⏎", "use", Some(KeyCode::Enter)),
                ("esc", "back", Some(KeyCode::Esc)),
            ]
        } else {
            &[
                ("↑↓", "light", None),
                ("space", "on/off", key(' ')),
                ("←→", "adjust", None),
                ("tab", "slider", Some(KeyCode::Tab)),
                ("c", "colour", key('c')),
                ("s", "scenes", key('s')),
                ("f", "fold", key('f')),
            ]
        };
        let mut x = area.x + 1;
        for (name, text, key) in hints {
            let width = (name.chars().count() + text.chars().count()) as u16 + 3;
            if x + width > area.right() {
                break;
            }
            let spot = Rect::new(x, area.y, width, 1);
            let mut line = Line::from(vec![
                Span::raw(format!(" {name} ")).bold(),
                Span::raw(format!("{text} ")).dim(),
            ]);
            if let Some(key) = key {
                if self.hovers(spot) {
                    line = Line::from(format!(" {name} {text} ")).reversed();
                }
                self.hits.push((spot, Hit::Key(*key)));
            }
            frame.render_widget(line, spot);
            x += width + 1;
        }
    }

    fn draw_list(&mut self, frame: &mut Frame, area: Rect) {
        let block = panel("", Color::DarkGray);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let height = usize::from(inner.height);
        self.offset = scroll(self.offset, self.selected, height);
        // air between the rooms, if everything still fits
        let heads = self.rows.iter().skip(1).filter(|r| !r.indent).count();
        let airy = self.rows.len() + heads <= height;
        if self.rows.len() <= height {
            self.offset = 0;
        }
        let mut y = inner.y;
        for index in self.offset..self.rows.len() {
            if airy && index > 0 && !self.rows[index].indent {
                y += 1;
            }
            if y >= inner.bottom() {
                break;
            }
            self.draw_row(frame, index, Rect::new(inner.x, y, inner.width, 1));
            y += 1;
        }
    }

    fn draw_row(&mut self, frame: &mut Frame, index: usize, area: Rect) {
        let row = &self.rows[index];
        let (indent, folded, reachable) = (row.indent, row.folded, row.reachable);
        let name = row.name.clone();
        let look = self.look(index);
        let selected = index == self.selected;
        let lit = look.on && reachable;
        let tint = paint(shown_color(&look));
        let quiet = if selected {
            Style::new()
        } else {
            Style::new().fg(Color::DarkGray)
        };
        self.hits.push((area, Hit::Row(index)));
        if selected {
            let style = Style::new().bg(Color::DarkGray);
            frame.buffer_mut().set_style(area, style);
        }

        // from the right: switch, value, small brightness bar
        let right = area.right();
        let mut end = right;
        if reachable && area.width >= 16 {
            let switch = Rect::new(right - 5, area.y, 5, 1);
            let knob = if lit {
                Line::from(" ━━● ").style(Style::new().fg(tint))
            } else {
                Line::from(" ●━━ ").style(quiet)
            };
            frame.render_widget(knob, switch);
            self.hover(frame, Rect::new(right - 4, area.y, 3, 1));
            self.hits.push((switch, Hit::Switch(index)));
            end -= 5;
        }
        let value = match (reachable, look.on, look.brightness) {
            (false, ..) => "offline ".to_owned(),
            (true, true, Some(b)) => format!("{b:.0}%"),
            _ => String::new(),
        };
        let width = if reachable { 5 } else { 8 }.min(end - area.x);
        end -= width;
        let spot = Rect::new(end, area.y, width, 1);
        frame.render_widget(Line::from(value).right_aligned(), spot);
        if reachable && look.brightness.is_some() && area.width >= 36 {
            end -= LEVEL;
            let bar = Rect::new(end, area.y, LEVEL, 1);
            let share = look.brightness.filter(|_| lit).unwrap_or(0.0) / 100.0;
            let filled = (share * f64::from(LEVEL)).ceil() as u16;
            for cell in 0..LEVEL {
                let (symbol, style) = if cell < filled {
                    ("━", Style::new().fg(tint))
                } else {
                    ("─", quiet)
                };
                let buffer = frame.buffer_mut();
                buffer.set_string(bar.x + cell, bar.y, symbol, style);
            }
            self.hover(frame, bar);
            self.hits.push((bar, Hit::Level(index)));
        }

        // from the left: mark, fold arrow, name
        if selected {
            let style = Style::new().fg(tint);
            frame.buffer_mut().set_string(area.x, area.y, "▌", style);
        }
        let start = area.x + if indent { 5 } else { 3 };
        if let Some(folded) = folded {
            let arrow = Rect::new(area.x + 1, area.y, 2, 1).intersection(area);
            let symbol = if folded { "▸" } else { "▾" };
            frame.render_widget(Line::from(symbol).style(quiet), arrow);
            self.hover(frame, Rect { width: 1, ..arrow });
            self.hits.push((arrow, Hit::Fold(index)));
        }
        let mut style = if lit {
            Style::new()
        } else {
            Style::new().dim()
        };
        if !indent {
            style = style.add_modifier(Modifier::BOLD);
        }
        let spot = Rect::new(start, area.y, end.saturating_sub(start + 1), 1);
        let spot = spot.intersection(area);
        if self.hovers(Rect::new(area.x, area.y, end - area.x, 1)) {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        frame.render_widget(Span::styled(fit(&name, spot.width), style), spot);
    }

    /// Light up what the pointer is on.
    fn hover(&self, frame: &mut Frame, area: Rect) {
        if self.hovers(area) {
            let style = Style::new().add_modifier(Modifier::REVERSED);
            frame.buffer_mut().set_style(area, style);
        }
    }

    fn draw_detail(&mut self, frame: &mut Frame, area: Rect) {
        let Some(row) = self.rows.get(self.selected) else {
            let text = Paragraph::new(" No lights found on this bridge.");
            frame.render_widget(text.block(panel("", Color::DarkGray)), area);
            return;
        };
        let look = self.look(self.selected);
        let tint = shown_color(&look);
        let border = if look.on {
            paint(tint)
        } else {
            Color::DarkGray
        };
        let block = panel(&format!(" {} ", row.name), border);
        let inner = block.inner(area).inner(Margin::new(1, 0));
        frame.render_widget(block, area);
        if inner.width < 16 || inner.height == 0 {
            return;
        }

        let controls = Control::available(&look);
        let swatches = Swatch::available(&look);
        let height = usize::from(inner.height);
        // thick bars, then air, as far as there is room
        let thick = if height >= controls.len() * 4 + 10 {
            2
        } else {
            1
        };
        let gap = u16::from(height >= controls.len() * 3 + 8);

        let mut y = inner.y + gap;
        for (x, text, on) in [(0, "On", true), (7, "Off", false)] {
            let fill = match (look.on == on, on) {
                (true, true) => Some(tint),
                (true, false) => Some((150, 150, 150)),
                _ => None,
            };
            let spot = Rect::new(inner.x + x, y, 6, 1);
            self.button(frame, spot, text, fill, Hit::Power(on));
        }
        y += 1 + gap;

        for control in controls {
            if y + 1 + thick > inner.bottom() {
                return;
            }
            let label = Rect::new(inner.x, y, inner.width, 1);
            let line = Rect::new(inner.x, y + 1, inner.width, thick);
            self.draw_slider(frame, control, &look, label, line);
            y += 1 + thick + gap;
        }

        if !swatches.is_empty() && y < inner.bottom() {
            let width = ((inner.width + 1) / swatches.len() as u16).clamp(2, 6) - 1;
            for (i, swatch) in swatches.into_iter().enumerate() {
                let x = inner.x + i as u16 * (width + 1);
                let spot = Rect::new(x, y, width, 1).intersection(inner);
                let mark = if self.swatch == Some(i) { "●" } else { "" };
                let fill = Some(swatch.rgb());
                self.button(frame, spot, mark, fill, Hit::Swatch(swatch));
            }
            y += 1 + gap;
        }
        let rest = Rect::new(inner.x, y, inner.width, inner.bottom().saturating_sub(y));
        self.draw_scenes(frame, rest, tint);
    }

    fn draw_scenes(&mut self, frame: &mut Frame, area: Rect, tint: Rgb) {
        let scenes = self.scenes();
        if scenes.is_empty() || area.height < 2 {
            return;
        }
        frame.render_widget(Line::from("Scenes").bold(), area);
        let area = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
        let longest = scenes.iter().map(|s| Span::raw(&s.name).width()).max();
        let width = (longest.unwrap_or(0) as u16 + 2)
            .clamp(10, 24)
            .min(area.width);
        let columns = usize::from(((area.width + 1) / (width + 1)).max(1));
        self.scene_columns = columns;
        // a free line between the rows, if all of them still fit
        let lines = scenes.len().div_ceil(columns);
        let step = if lines * 2 <= usize::from(area.height) + 1 {
            2
        } else {
            1
        };
        let visible = usize::from(area.height).div_ceil(step);
        if let Some(scene) = self.scene {
            self.scene_offset = scroll(self.scene_offset, scene / columns, visible);
        }
        self.scene_offset = self.scene_offset.min(lines.saturating_sub(visible));
        let first = self.scene_offset * columns;
        let shown = scenes.iter().enumerate().skip(first);
        for (index, scene) in shown.take(visible * columns) {
            let (line, column) = ((index - first) / columns, index % columns);
            let spot = Rect::new(
                area.x + column as u16 * (width + 1),
                area.y + (line * step) as u16,
                width,
                1,
            );
            let fill = (self.scene == Some(index)).then_some(tint);
            let name = fit(&scene.name, width.saturating_sub(2));
            self.button(frame, spot, &name, fill, Hit::Scene(index));
        }
    }

    fn draw_slider(
        &mut self,
        frame: &mut Frame,
        control: Control,
        look: &Look,
        label: Rect,
        line: Rect,
    ) {
        let active = self.scene.is_none() && self.control == control;
        let position = self.position(control, look);
        let (hue, saturation) = self.hs(look);
        let value = match (control, position) {
            (_, None) => "–".to_owned(),
            (Control::Brightness | Control::Saturation, Some(p)) => format!("{:.0}%", p * 100.0),
            (Control::White, _) => {
                let kelvin = 1_000_000.0 / look.mirek.unwrap_or(MIREK_MAX);
                format!("{:.0} K", (kelvin / 50.0).round() * 50.0)
            }
            (Control::Hue, _) => format!("{hue:.0}°"),
        };
        let marker = if active { "▸ " } else { "  " };
        let mut title = Line::from(vec![marker.into(), control.label().into()]);
        if active {
            title = title.bold();
        }
        frame.render_widget(title, label);
        frame.render_widget(Line::from(value).right_aligned(), label);

        let less = Rect { width: 3, ..line };
        let more = Rect {
            x: line.right() - 3,
            ..less
        };
        self.button(frame, less, "−", None, Hit::Step(control, false));
        self.button(frame, more, "+", None, Hit::Step(control, true));
        let bar = line.inner(Margin::new(4, 0));
        self.hits.push((bar, Hit::Slider(control)));

        let last = f64::from(bar.width.saturating_sub(1).max(1));
        let handle = position.map(|p| (p.clamp(0.0, 1.0) * last).round() as u16);
        let body = shown_color(look);
        for cell in 0..bar.width {
            let at = f64::from(cell) / last;
            let tint = match control {
                // from dim to bright
                Control::Brightness => {
                    let dim = |c: u8| (f64::from(c) * (0.35 + 0.65 * at)).round() as u8;
                    (dim(body.0), dim(body.1), dim(body.2))
                }
                Control::White => color::mirek_to_rgb(MIREK_MAX - at * (MIREK_MAX - MIREK_MIN)),
                Control::Hue => color::hs_to_rgb(at * 360.0, 1.0),
                Control::Saturation => {
                    let hue = if saturation == 0.0 && position.is_none() {
                        0.0
                    } else {
                        hue
                    };
                    color::hs_to_rgb(hue, at)
                }
            };
            let filled =
                control != Control::Brightness || (look.on && handle.is_some_and(|h| cell <= h));
            let mut style = Style::new().bg(Color::DarkGray);
            if filled {
                style = Style::new().bg(paint(tint)).fg(ink(tint));
            }
            let symbol = if handle == Some(cell) { "┃" } else { " " };
            for y in bar.top()..bar.bottom() {
                let buffer = frame.buffer_mut();
                buffer.set_string(bar.x + cell, y, symbol, style.bold());
            }
        }
    }
}

/// Width of the small brightness bar in the list.
const LEVEL: u16 = 10;

/// Black or white, whichever is readable on this colour.
fn ink((r, g, b): Rgb) -> Color {
    let light = u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114;
    paint(if light > 110_000 {
        (0, 0, 0)
    } else {
        (255, 255, 255)
    })
}

/// Shorten to this many cells.
fn fit(text: &str, width: u16) -> String {
    let width = usize::from(width);
    if Span::raw(text).width() <= width {
        return text.to_owned();
    }
    let mut short = text.to_owned();
    while !short.is_empty() && Span::raw(&short).width() + 1 > width {
        short.pop();
    }
    format!("{}…", short.trim_end())
}

fn panel(title: &str, border: Color) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(border))
        .title(Span::styled(
            title.to_owned(),
            Style::new().fg(Color::Reset).bold(),
        ))
}

fn draw_help(frame: &mut Frame) {
    let keys = [
        ("↑ ↓", "choose a room or light"),
        ("space", "switch on or off"),
        ("← →", "move the slider (shift: fine)"),
        ("tab", "next slider"),
        ("1 … 9, 0", "brightness 10 … 90, 100%"),
        ("+ −", "brighter, darker"),
        ("c", "next colour (shift: back)"),
        ("s", "scenes of the room"),
        ("f", "hide or show the lamps of a room"),
        ("a", "all lights on or off"),
        ("mouse", "click, drag, scroll anything"),
        ("right click", "switch on or off"),
        ("q", "quit"),
    ];
    let full = frame.area();
    let (width, height) = (50.min(full.width), (keys.len() as u16 + 2).min(full.height));
    let area = Rect::new(
        (full.width - width) / 2,
        (full.height - height) / 2,
        width,
        height,
    );
    let lines = keys
        .map(|(key, text)| Line::from(vec![Span::raw(format!(" {key:<12}")).bold(), text.into()]));
    frame.render_widget(Clear, area);
    let help = Paragraph::new(lines.to_vec()).block(panel(" Keys ", Color::Reset));
    frame.render_widget(help, area);
}

fn scroll(offset: usize, selected: usize, height: usize) -> usize {
    if selected < offset {
        selected
    } else if height > 0 && selected >= offset + height {
        selected + 1 - height
    } else {
        offset
    }
}

fn shown_color(look: &Look) -> Rgb {
    match (look.mirek, look.xy) {
        (Some(mirek), _) => color::mirek_to_rgb(mirek),
        (None, Some(xy)) => color::xy_to_rgb(xy),
        (None, None) => (255, 220, 160),
    }
}

/// Old macOS Terminal knows 256 colours only and garbles the rest.
fn paint((r, g, b): Rgb) -> Color {
    static LIMITED: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        std::env::var("TERM_PROGRAM").is_ok_and(|t| t == "Apple_Terminal")
            && std::env::var_os("COLORTERM").is_none()
    });
    if !*LIMITED {
        return Color::Rgb(r, g, b);
    }
    let level = |c: u8| (u16::from(c) * 5 + 127) / 255;
    Color::Indexed((16 + 36 * level(r) + 6 * level(g) + level(b)) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::resources;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn app() -> App {
        App::new(Home::parse(&resources()))
    }

    fn press(app: &mut App, code: KeyCode) {
        app.input(&Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        terminal.backend().to_string()
    }

    fn go_to(app: &mut App, name: &str) {
        let row = app.rows.iter().position(|r| r.name == name).unwrap();
        app.select(row);
    }

    #[test]
    fn draws_at_any_size() {
        let mut app = app();
        for (width, height) in [(1, 1), (10, 4), (24, 8), (80, 24), (200, 60)] {
            for help in [false, true] {
                app.help = help;
                screen(&mut app, width, height);
            }
        }
        app.help = false;
        go_to(&mut app, "Living room");
        let text = screen(&mut app, 100, 30);
        for part in ["Kitchen", "Floor lamp", "Brightness", "Saturation", "Relax"] {
            assert!(text.contains(part), "{part} missing in\n{text}");
        }
    }

    #[test]
    fn empty_home_is_fine() {
        let mut app = App::new(Home::default());
        for code in [
            KeyCode::Down,
            KeyCode::Char(' '),
            KeyCode::Right,
            KeyCode::Char('a'),
        ] {
            press(&mut app, code);
        }
        assert!(app.outbox.is_empty());
        screen(&mut app, 80, 24);
    }

    #[test]
    fn keys_change_the_selected_light() {
        let mut app = app();
        go_to(&mut app, "Table");
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char('3'));
        press(&mut app, KeyCode::Right);
        let look = app.look(app.selected);
        assert!(look.on);
        assert_eq!(look.brightness, Some(35.0));
        assert_eq!(app.outbox.len(), 3);
    }

    #[test]
    fn hue_keeps_moving_and_survives_white() {
        let mut app = app();
        go_to(&mut app, "Floor lamp");
        app.set_position(Control::Hue, 0.5);
        for _ in 0..4 {
            app.step(Control::Hue, true, false);
        }
        let look = app.look(app.selected);
        assert!((app.hs(&look).0 - 252.0).abs() < 0.5, "{:?}", app.hs(&look));
        app.set_position(Control::Saturation, 0.0);
        app.set_position(Control::Saturation, 0.8);
        let look = app.look(app.selected);
        assert!((app.hs(&look).0 - 252.0).abs() < 0.5, "{:?}", app.hs(&look));
    }

    #[test]
    fn mouse_drags_a_slider_to_its_end() {
        let mut app = app();
        go_to(&mut app, "Counter");
        screen(&mut app, 100, 30);
        let bar = app
            .hits
            .iter()
            .find(|(_, h)| matches!(h, Hit::Slider(Control::Brightness)))
            .unwrap()
            .0;
        let mouse = |kind, column| {
            Event::Mouse(MouseEvent {
                kind,
                column,
                row: bar.y,
                modifiers: KeyModifiers::NONE,
            })
        };
        app.input(&mouse(MouseEventKind::Down(MouseButton::Left), bar.x));
        assert_eq!(app.look(app.selected).brightness, Some(1.0));
        app.input(&mouse(MouseEventKind::Drag(MouseButton::Left), 99));
        assert_eq!(app.look(app.selected).brightness, Some(100.0));
    }

    fn click(app: &mut App, button: MouseButton, wanted: impl Fn(&Hit) -> bool) {
        screen(app, 110, 34);
        let area = app.hits.iter().find(|(_, h)| wanted(h)).unwrap().0;
        for kind in [MouseEventKind::Down(button), MouseEventKind::Up(button)] {
            app.input(&Event::Mouse(MouseEvent {
                kind,
                column: area.x,
                row: area.y,
                modifiers: KeyModifiers::NONE,
            }));
        }
    }

    #[test]
    fn everything_can_be_clicked() {
        const LEFT: MouseButton = MouseButton::Left;
        let mut app = app();
        let table = app.rows.iter().position(|r| r.name == "Table").unwrap();
        click(
            &mut app,
            LEFT,
            |h| matches!(h, Hit::Switch(r) if *r == table),
        );
        assert!(app.selected == table && app.look(table).on);
        click(
            &mut app,
            MouseButton::Right,
            |h| matches!(h, Hit::Row(r) if *r == table),
        );
        assert!(!app.look(table).on);
        click(&mut app, LEFT, |h| matches!(h, Hit::Power(true)));
        assert!(app.look(table).on);
        click(
            &mut app,
            LEFT,
            |h| matches!(h, Hit::Level(r) if *r == table),
        );
        assert_eq!(app.look(table).brightness, Some(1.0));
        click(&mut app, LEFT, |h| {
            matches!(h, Hit::Step(Control::Brightness, true))
        });
        assert_eq!(app.look(table).brightness, Some(6.0));
        click(
            &mut app,
            LEFT,
            |h| matches!(h, Hit::Swatch(Swatch::White(m)) if *m == 200.0),
        );
        assert_eq!(app.look(table).mirek, Some(200.0));
        click(&mut app, LEFT, |h| matches!(h, Hit::Scene(1)));
        assert!(matches!(app.outbox.last(), Some(Job::Scene(_))));
        click(&mut app, LEFT, |h| {
            matches!(h, Hit::Key(KeyCode::Char('a')))
        });
        assert!(app.home.lights.iter().all(|l| !l.look.on));
        click(&mut app, LEFT, |h| {
            matches!(h, Hit::Key(KeyCode::Char('q')))
        });
        assert!(app.quit);
    }

    #[test]
    fn folding_hides_lamps_and_survives_a_reload() {
        let mut app = app();
        let before = app.rows.len();
        go_to(&mut app, "Table");
        press(&mut app, KeyCode::Char('f'));
        assert_eq!(app.rows[app.selected].name, "Kitchen");
        assert_eq!(app.rows.len(), before - 2);
        app.replace_home(app.home.clone());
        assert_eq!(app.rows.len(), before - 2);
        press(&mut app, KeyCode::Char('f'));
        assert_eq!(app.rows.len(), before);
    }

    #[test]
    fn swatches_can_be_reached_by_key() {
        let mut app = app();
        go_to(&mut app, "Floor lamp");
        press(&mut app, KeyCode::Char('c'));
        assert_eq!(app.look(app.selected).mirek, Some(454.0));
        press(&mut app, KeyCode::Char('C'));
        let look = app.look(app.selected);
        assert!((app.hs(&look).0 - 325.0).abs() < 0.5);
    }

    #[test]
    fn reload_keeps_the_selection() {
        let mut app = app();
        go_to(&mut app, "Desk");
        let mut home = app.home.clone();
        home.lights.retain(|l| l.name != "Ceiling");
        app.replace_home(home);
        assert_eq!(app.rows[app.selected].name, "Desk");
    }
}
