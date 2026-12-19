//! Lights, rooms and scenes, read from the bridge's JSON.

use serde::Serialize;
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Light(String),
    Group(String),
}

/// The controllable part, the same for a lamp and a whole room.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Look {
    pub on: bool,
    /// Percent; `None` if the device can only be switched.
    pub brightness: Option<f64>,
    /// White tone; `None` while the lamp shows a colour.
    pub mirek: Option<f64>,
    pub xy: Option<(f64, f64)>,
    pub has_white: bool,
    pub has_color: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Light {
    pub id: String,
    pub name: String,
    pub reachable: bool,
    #[serde(flatten)]
    pub look: Look,
    #[serde(skip)]
    pub device: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupKind {
    Home,
    Room,
    Zone,
}

#[derive(Clone, Debug, Serialize)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub kind: GroupKind,
    #[serde(flatten)]
    pub look: Look,
    /// IDs of the lights in this group.
    pub lights: Vec<String>,
    /// ID of the bridge's `grouped_light` service, used for switching.
    #[serde(skip)]
    pub service: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Scene {
    pub id: String,
    pub name: String,
    /// ID of the room or zone it belongs to.
    pub group: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Home {
    pub groups: Vec<Group>,
    pub lights: Vec<Light>,
    pub scenes: Vec<Scene>,
}

/// A wish to change something. Later wishes overwrite earlier ones.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Change {
    pub on: Option<bool>,
    pub brightness: Option<f64>,
    pub mirek: Option<f64>,
    pub xy: Option<(f64, f64)>,
}

pub const MIREK_MIN: f64 = 153.0;
pub const MIREK_MAX: f64 = 500.0;

impl Change {
    pub fn on(on: bool) -> Self {
        Self {
            on: Some(on),
            ..Self::default()
        }
    }

    pub fn merge(&mut self, later: &Change) {
        self.on = later.on.or(self.on);
        self.brightness = later.brightness.or(self.brightness);
        // white and colour exclude each other
        if later.mirek.is_some() {
            (self.mirek, self.xy) = (later.mirek, None);
        }
        if later.xy.is_some() {
            (self.xy, self.mirek) = (later.xy, None);
        }
    }

    pub fn body(&self) -> Value {
        let mut body = json!({});
        if let Some(on) = self.on {
            body["on"] = json!({ "on": on });
        }
        if let Some(brightness) = self.brightness {
            body["dimming"] = json!({ "brightness": brightness.clamp(1.0, 100.0) });
        }
        if let Some(mirek) = self.mirek {
            let mirek = mirek.clamp(MIREK_MIN, MIREK_MAX).round() as u16;
            body["color_temperature"] = json!({ "mirek": mirek });
        }
        if let Some((x, y)) = self.xy {
            let round = |v: f64| (v.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0;
            body["color"] = json!({ "xy": { "x": round(x), "y": round(y) } });
        }
        body
    }
}

impl Look {
    pub fn apply(&mut self, change: &Change) {
        if let Some(on) = change.on {
            self.on = on;
        }
        if change.brightness.is_some() && self.brightness.is_some() {
            self.brightness = change.brightness;
        }
        if change.mirek.is_some() && self.has_white {
            self.mirek = change.mirek;
        }
        if change.xy.is_some() && self.has_color {
            (self.xy, self.mirek) = (change.xy, None);
        }
    }

    /// Take over the fields present in a (possibly partial) bridge object.
    fn patch(&mut self, data: &Value) {
        if let Some(on) = data["on"]["on"].as_bool() {
            self.on = on;
        }
        if let Some(brightness) = data["dimming"]["brightness"].as_f64() {
            self.brightness = Some(brightness);
        }
        if let (Some(x), Some(y)) = (
            data["color"]["xy"]["x"].as_f64(),
            data["color"]["xy"]["y"].as_f64(),
        ) {
            self.xy = Some((x, y));
            self.has_color = true;
        }
        if let Some(white) = data["color_temperature"].as_object() {
            self.has_white = true;
            if let Some(mirek) = white.get("mirek") {
                self.mirek = mirek.as_f64(); // null while showing a colour
            }
        }
    }
}

/// Names come from the network: keep control characters out of the terminal.
fn clean(value: &Value) -> String {
    let text = value.as_str().unwrap_or("?");
    text.chars().filter(|c| !c.is_control()).take(64).collect()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

impl Home {
    /// Build from the answer to `GET /clip/v2/resource`.
    pub fn parse(resources: &[Value]) -> Self {
        let of = |kind: &'static str| resources.iter().filter(move |r| r["type"] == kind);

        let mut lights: Vec<Light> = of("light")
            .map(|r| {
                let mut look = Look::default();
                look.patch(r);
                let device = text(&r["owner"]["rid"]);
                let offline = of("zigbee_connectivity")
                    .any(|z| z["owner"]["rid"] == r["owner"]["rid"] && z["status"] != "connected");
                Light {
                    id: text(&r["id"]),
                    name: clean(&r["metadata"]["name"]),
                    reachable: !offline,
                    look,
                    device,
                }
            })
            .collect();
        lights.sort_by_key(|l| l.name.to_lowercase());

        let mut groups = Vec::new();
        for (kind, name) in [
            (GroupKind::Home, "bridge_home"),
            (GroupKind::Room, "room"),
            (GroupKind::Zone, "zone"),
        ] {
            for r in of(name) {
                let service = r["services"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|s| s["rtype"] == "grouped_light")
                    .map(|s| text(&s["rid"]));
                let Some(service) = service else { continue };
                let children: Vec<&str> = r["children"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["rid"].as_str())
                    .collect();
                // rooms list devices, zones list lights
                let members = lights.iter().filter(|l| {
                    kind == GroupKind::Home
                        || children.contains(&l.id.as_str())
                        || children.contains(&l.device.as_str())
                });
                let members: Vec<String> = members.map(|l| l.id.clone()).collect();
                if members.is_empty() {
                    continue;
                }
                let mut look = Look::default();
                if let Some(g) = of("grouped_light").find(|g| g["id"] == service.as_str()) {
                    look.patch(g);
                }
                groups.push(Group {
                    id: text(&r["id"]),
                    name: if kind == GroupKind::Home {
                        "All lights".into()
                    } else {
                        clean(&r["metadata"]["name"])
                    },
                    kind,
                    look,
                    lights: members,
                    service,
                });
            }
        }
        groups.sort_by_key(|g| (g.kind, g.name.to_lowercase()));

        let mut scenes: Vec<Scene> = of("scene")
            .map(|r| Scene {
                id: text(&r["id"]),
                name: clean(&r["metadata"]["name"]),
                group: text(&r["group"]["rid"]),
            })
            .collect();
        scenes.sort_by_key(|s| s.name.to_lowercase());

        let mut home = Self {
            groups,
            lights,
            scenes,
        };
        home.derive_group_colors();
        home
    }

    /// The bridge reports no colour for groups, so show that of the first
    /// lit lamp that has one.
    fn derive_group_colors(&mut self) {
        for group in &mut self.groups {
            let members = || self.lights.iter().filter(|l| group.lights.contains(&l.id));
            group.look.has_white = members().any(|l| l.look.has_white);
            group.look.has_color = members().any(|l| l.look.has_color);
            let pick = members()
                .filter(|l| l.look.mirek.is_some() || l.look.xy.is_some())
                .max_by_key(|l| (l.look.on, l.look.has_color));
            if let Some(light) = pick {
                (group.look.mirek, group.look.xy) = (light.look.mirek, light.look.xy);
            }
        }
    }

    /// Apply one live update. Returns false if a full reload is needed.
    pub fn patch(&mut self, resource: &Value) -> bool {
        let id = resource["id"].as_str().unwrap_or_default();
        match resource["type"].as_str() {
            Some("light") => {
                if resource["metadata"].is_object() {
                    return false; // renamed
                }
                let Some(light) = self.lights.iter_mut().find(|l| l.id == id) else {
                    return false;
                };
                light.look.patch(resource);
                self.derive_group_colors();
            }
            Some("grouped_light") => {
                if let Some(group) = self.groups.iter_mut().find(|g| g.service == id) {
                    let (mirek, xy) = (group.look.mirek, group.look.xy);
                    group.look.patch(resource);
                    (group.look.mirek, group.look.xy) = (mirek, xy);
                }
            }
            Some("room" | "zone" | "zigbee_connectivity") => return false,
            _ => {}
        }
        true
    }

    /// Show a change at once, before the bridge confirms it.
    pub fn apply(&mut self, target: &Target, change: &Change) {
        match target {
            Target::Light(id) => {
                if let Some(light) = self.lights.iter_mut().find(|l| l.id == *id) {
                    light.look.apply(change);
                }
                for group in &mut self.groups {
                    if group.lights.contains(id) {
                        let mut members =
                            self.lights.iter().filter(|l| group.lights.contains(&l.id));
                        group.look.on = members.any(|l| l.look.on);
                    }
                }
            }
            Target::Group(service) => {
                let Some(group) = self.groups.iter_mut().find(|g| g.service == *service) else {
                    return;
                };
                group.look.apply(change);
                let members = group.lights.clone();
                for light in &mut self.lights {
                    if members.contains(&light.id) {
                        light.look.apply(change);
                    }
                }
                for group in &mut self.groups {
                    let mut lights = self.lights.iter().filter(|l| group.lights.contains(&l.id));
                    group.look.on = lights.any(|l| l.look.on);
                }
            }
        }
    }

    /// Find a room, zone or lamp by name: exact first, then a unique part of it.
    pub fn find(&self, name: &str) -> Result<(Target, &Look, &str), String> {
        let wanted = name.trim().to_lowercase();
        if wanted.is_empty() {
            return Err("please give a name".into());
        }
        let groups = self.groups.iter().map(|g| {
            let target = Target::Group(g.service.clone());
            (target, &g.look, g.name.as_str(), g.kind)
        });
        if matches!(wanted.as_str(), "all" | "alle" | "alles")
            && let Some((t, l, n, _)) = groups.clone().find(|g| g.3 == GroupKind::Home)
        {
            return Ok((t, l, n));
        }
        let lights = self
            .lights
            .iter()
            .map(|l| (Target::Light(l.id.clone()), &l.look, l.name.as_str()));
        let all: Vec<_> = groups.map(|(t, l, n, _)| (t, l, n)).chain(lights).collect();
        if let Some(hit) = all.iter().find(|(_, _, n)| n.to_lowercase() == wanted) {
            return Ok(hit.clone());
        }
        let hits: Vec<_> = all
            .iter()
            .filter(|(_, _, n)| n.to_lowercase().contains(&wanted))
            .collect();
        match hits.as_slice() {
            [hit] => Ok((*hit).clone()),
            [] => Err(format!("nothing called \"{name}\" (see: huetui list)")),
            _ => {
                let names: Vec<_> = hits.iter().map(|(_, _, n)| *n).collect();
                Err(format!("\"{name}\" is ambiguous: {}", names.join(", ")))
            }
        }
    }
}
