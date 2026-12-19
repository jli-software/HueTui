//! The interface.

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
}

/// What a mouse click at some place means.
#[derive(Clone)]
enum Hit {
    Row(usize),
    Switch(usize),
    Slider(Control),
    Scene(usize),
}

struct App {
    home: Home,
    rows: Vec<Row>,
    selected: usize,
    offset: usize,
    control: Control,
    /// Selected scene while the scene list has the focus.
    scene: Option<usize>,
    scene_offset: usize,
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

fn rows(home: &Home) -> Vec<Row> {
    let mut rows = Vec::new();
    let light_row = |id: &String, group: &str| {
        let light = home.lights.iter().find(|l| l.id == *id)?;
        Some(Row {
            target: Target::Light(id.clone()),
            name: light.name.clone(),
            indent: true,
            reachable: light.reachable,
            group: group.to_owned(),
        })
    };
    for group in &home.groups {
        rows.push(Row {
            target: Target::Group(group.service.clone()),
            name: group.name.clone(),
            indent: false,
            reachable: true,
            group: group.id.clone(),
        });
        if group.kind == GroupKind::Room {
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
            rows: rows(&home),
            home,
            selected: 0,
            offset: 0,
            control: Control::Brightness,
            scene: None,
            scene_offset: 0,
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
        self.rows = rows(&home);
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
            let count = self.scenes().len();
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => self.scene = Some(scene.saturating_sub(1)),
                KeyCode::Down | KeyCode::Char('j') => {
                    self.scene = Some((scene + 1).min(count.saturating_sub(1)));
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
        let hit = self.hits.iter().rev().find(|(area, _)| area.contains(at));
        let hit = hit.cloned();
        match mouse.kind {
            MouseEventKind::Down(_) if self.help => self.help = false,
            MouseEventKind::Down(MouseButton::Left) => match hit {
                Some((_, Hit::Row(row))) => self.select(row),
                Some((_, Hit::Switch(row))) => {
                    self.select(row);
                    self.toggle(row);
                }
                Some((area, Hit::Slider(control))) => {
                    self.control = control;
                    self.dragging = Some((control, area));
                    self.drag(mouse.column);
                }
                Some((_, Hit::Scene(index))) => self.recall(index),
                None => {}
            },
            MouseEventKind::Drag(MouseButton::Left) => self.drag(mouse.column),
            MouseEventKind::Up(_) => self.dragging = None,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = mouse.kind == MouseEventKind::ScrollUp;
                match hit {
                    Some((_, Hit::Slider(control))) => self.step(control, up, false),
                    _ if up => self.select(self.selected.saturating_sub(1)),
                    _ => self.select(self.selected + 1),
                }
            }
            _ => {}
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
        let [main, footer] =
            Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).areas(frame.area());
        let left = (main.width * 2 / 5).clamp(22, 44);
        let [list, detail] =
            Layout::horizontal([Constraint::Length(left), Constraint::Min(10)]).areas(main);
        self.draw_list(frame, list);
        self.draw_detail(frame, detail);
        let line = match &self.message {
            Some(message) => Line::from(format!(" {message}")).red(),
            None if self.scene.is_some() => {
                hints(&[("↑↓", "scene"), ("⏎", "use"), ("esc", "back")])
            }
            None => hints(&[
                ("↑↓", "light"),
                ("space", "on/off"),
                ("←→", "adjust"),
                ("tab", "slider"),
                ("s", "scenes"),
                ("?", "help"),
                ("q", "quit"),
            ]),
        };
        frame.render_widget(line, footer);
        if self.help {
            draw_help(frame);
        }
    }

    fn draw_list(&mut self, frame: &mut Frame, area: Rect) {
        let block = panel(" HueTui ", self.scene.is_none());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let height = usize::from(inner.height);
        self.offset = scroll(self.offset, self.selected, height);
        for (line, index) in (self.offset..self.rows.len()).take(height).enumerate() {
            let row = &self.rows[index];
            let look = self.look(index);
            let area = Rect::new(inner.x, inner.y + line as u16, inner.width, 1);
            let value = match (row.reachable, look.on, look.brightness) {
                (false, ..) => "offline".to_owned(),
                (_, false, _) => "off".to_owned(),
                (_, true, Some(b)) => format!("{b:.0}%"),
                (_, true, None) => "on".to_owned(),
            };
            let indent = if row.indent { 3 } else { 1 };
            let dot = if look.on && row.reachable {
                Span::styled("●", Style::new().fg(paint(shown_color(&look))))
            } else {
                Span::styled("○", Style::new().fg(Color::DarkGray))
            };
            let mut name = Style::new();
            if !row.indent {
                name = name.add_modifier(Modifier::BOLD);
            }
            if !row.reachable {
                name = name.fg(Color::DarkGray);
            }
            let left = Line::from(vec![
                Span::raw(" ".repeat(indent)),
                dot,
                Span::raw(" "),
                Span::styled(row.name.clone(), name),
            ]);
            let width = value.chars().count() as u16 + 1;
            let [name_area, value_area] =
                Layout::horizontal([Constraint::Min(0), Constraint::Length(width)]).areas(area);
            frame.render_widget(left, name_area);
            frame.render_widget(Line::from(value).dark_gray(), value_area);
            if index == self.selected {
                let style = Style::new().add_modifier(Modifier::REVERSED);
                frame.buffer_mut().set_style(area, style);
            }
            self.hits.push((area, Hit::Row(index)));
            let switch = Rect::new(area.x, area.y, (indent as u16 + 2).min(area.width), 1);
            self.hits.push((switch, Hit::Switch(index)));
        }
    }

    fn draw_detail(&mut self, frame: &mut Frame, area: Rect) {
        let Some(row) = self.rows.get(self.selected) else {
            let text = Paragraph::new(" No lights found on this bridge.");
            frame.render_widget(text.block(panel("", false)), area);
            return;
        };
        let look = self.look(self.selected);
        let state = if look.on { "on" } else { "off" };
        let block = panel(&format!(" {} · {state} ", row.name), false);
        let inner = block.inner(area).inner(Margin::new(1, 0));
        frame.render_widget(block, area);

        let controls = Control::available(&look);
        let gap = if usize::from(inner.height) >= controls.len() * 3 + 5 {
            3
        } else {
            2
        };
        let mut y = inner.y;
        for control in controls {
            if y + 2 > inner.bottom() {
                return;
            }
            let label = Rect::new(inner.x, y, inner.width, 1);
            let bar = Rect::new(inner.x, y + 1, inner.width, 1);
            self.draw_slider(frame, control, &look, label, bar);
            self.hits.push((bar, Hit::Slider(control)));
            y += gap;
        }

        let scenes = self.scenes();
        let space = usize::from(inner.bottom().saturating_sub(y)).saturating_sub(1);
        if scenes.is_empty() || space == 0 {
            return;
        }
        let title = Line::from("Scenes").bold();
        frame.render_widget(title, Rect::new(inner.x, y, inner.width, 1));
        self.scene_offset = scroll(self.scene_offset, self.scene.unwrap_or(0), space);
        let visible = scenes
            .iter()
            .enumerate()
            .skip(self.scene_offset)
            .take(space);
        for (line, (index, scene)) in visible.enumerate() {
            let area = Rect::new(inner.x, y + 1 + line as u16, inner.width, 1);
            let mut text = Line::from(format!("  {}", scene.name));
            if self.scene == Some(index) {
                text = text.reversed();
            }
            frame.render_widget(text, area);
            self.hits.push((area, Hit::Scene(index)));
        }
    }

    fn draw_slider(
        &self,
        frame: &mut Frame,
        control: Control,
        look: &Look,
        label: Rect,
        bar: Rect,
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

        let last = f64::from(bar.width.saturating_sub(1).max(1));
        let handle = position.map(|p| (p.clamp(0.0, 1.0) * last).round() as u16);
        let body = shown_color(look);
        for cell in 0..bar.width {
            let at = f64::from(cell) / last;
            let tint = match control {
                Control::Brightness => body,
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
            let filled = control != Control::Brightness || handle.is_some_and(|h| cell <= h);
            let (symbol, style) = if handle == Some(cell) {
                ("█", Style::new())
            } else if filled {
                ("━", Style::new().fg(paint(tint)))
            } else {
                ("─", Style::new().fg(Color::DarkGray))
            };
            frame
                .buffer_mut()
                .set_string(bar.x + cell, bar.y, symbol, style);
        }
    }
}

fn panel(title: &str, active: bool) -> Block<'static> {
    let border = if active {
        Color::Reset
    } else {
        Color::DarkGray
    };
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(border))
        .title(Span::from(title.to_owned()).bold())
}

fn hints(keys: &[(&'static str, &'static str)]) -> Line<'static> {
    let mut spans = vec![Span::raw(" ")];
    for (key, text) in keys {
        spans.push(Span::raw(*key).bold());
        spans.push(Span::raw(format!(" {text}   ")).dark_gray());
    }
    Line::from(spans)
}

fn draw_help(frame: &mut Frame) {
    let keys = [
        ("↑ ↓", "choose a room or light"),
        ("space", "switch on or off"),
        ("← →", "move the slider (shift: fine)"),
        ("tab", "next slider"),
        ("1 … 9, 0", "brightness 10 … 90, 100%"),
        ("+ −", "brighter, darker"),
        ("s", "scenes of the room"),
        ("a", "all lights on or off"),
        ("mouse", "click, drag and scroll work too"),
        ("q", "quit"),
    ];
    let full = frame.area();
    let (width, height) = (46.min(full.width), (keys.len() as u16 + 2).min(full.height));
    let area = Rect::new(
        (full.width - width) / 2,
        (full.height - height) / 2,
        width,
        height,
    );
    let lines = keys
        .map(|(key, text)| Line::from(vec![Span::raw(format!(" {key:<10}")).bold(), text.into()]));
    frame.render_widget(Clear, area);
    let help = Paragraph::new(lines.to_vec()).block(panel(" Keys ", true));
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
