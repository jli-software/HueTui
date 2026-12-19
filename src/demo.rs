//! A made-up home, to try the app without a bridge.

use std::sync::Mutex;

use anyhow::Result;
use serde_json::{Value, json};

use crate::hue::{Bridge, SendError};
use crate::model::{Change, Home, Target};

pub struct Demo(Mutex<Home>);

impl Default for Demo {
    fn default() -> Self {
        Self(Mutex::new(Home::parse(&resources())))
    }
}

pub fn resources() -> Vec<Value> {
    // name, room, on, brightness, mirek, xy, colour lamp
    let lamps = [
        ("Ceiling", "Living room", true, 72.0, Some(366), true),
        ("Floor lamp", "Living room", true, 45.0, None, true),
        ("TV light", "Living room", true, 30.0, None, true),
        ("Counter", "Kitchen", true, 90.0, Some(250), false),
        ("Table", "Kitchen", false, 60.0, Some(300), false),
        ("Bedside left", "Bedroom", false, 20.0, Some(454), true),
        ("Bedside right", "Bedroom", false, 20.0, Some(454), true),
        ("Desk", "Office", true, 100.0, Some(200), true),
    ];
    let rooms = ["Living room", "Kitchen", "Bedroom", "Office"];
    let mut out = Vec::new();
    for (i, (name, _, on, brightness, mirek, color)) in lamps.iter().enumerate() {
        let mut light = json!({
            "type": "light", "id": format!("light-{i}"),
            "owner": { "rid": format!("device-{i}"), "rtype": "device" },
            "metadata": { "name": name }, "on": { "on": on },
            "dimming": { "brightness": brightness }, "color_temperature": { "mirek": mirek }
        });
        if *color {
            let (x, y) = if i == 1 { (0.55, 0.40) } else { (0.20, 0.12) };
            light["color"] = json!({ "xy": { "x": x, "y": y } });
        }
        out.push(light);
    }
    let group = |kind: &str, id: &str, name: &str, children: Vec<Value>| {
        json!({
            "type": kind, "id": id, "metadata": { "name": name }, "children": children,
            "services": [{ "rid": format!("{id}-service"), "rtype": "grouped_light" }]
        })
    };
    out.push(group("bridge_home", "home", "", vec![]));
    out.push(json!({ "type": "grouped_light", "id": "home-service",
        "on": { "on": true }, "dimming": { "brightness": 55.0 } }));
    for (r, room) in rooms.iter().enumerate() {
        let id = format!("room-{r}");
        let members = lamps.iter().enumerate().filter(|(_, l)| l.1 == *room);
        let children = members
            .clone()
            .map(|(i, _)| json!({ "rid": format!("device-{i}"), "rtype": "device" }));
        out.push(group("room", &id, room, children.collect()));
        let (count, sum) = members
            .clone()
            .fold((0.0, 0.0), |(c, s), (_, l)| (c + 1.0, s + l.3));
        out.push(json!({
            "type": "grouped_light", "id": format!("{id}-service"),
            "on": { "on": members.clone().any(|(_, l)| l.2) },
            "dimming": { "brightness": f64::round(sum / count) }
        }));
        for (s, scene) in ["Bright", "Relax", "Nightlight"].iter().enumerate() {
            out.push(json!({ "type": "scene", "id": format!("scene-{r}-{s}"),
                "metadata": { "name": scene }, "group": { "rid": id, "rtype": "room" } }));
        }
    }
    out
}

impl Bridge for Demo {
    fn home(&self) -> Result<Home> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn change(&self, target: &Target, change: &Change) -> Result<(), SendError> {
        self.0.lock().unwrap().apply(target, change);
        Ok(())
    }

    fn recall(&self, scene: &str) -> Result<(), SendError> {
        let mut home = self.0.lock().unwrap();
        let Some(scene) = home.scenes.iter().find(|s| s.id == scene).cloned() else {
            return Err(SendError::Failed("no such scene".into()));
        };
        let (brightness, mirek) = match scene.name.as_str() {
            "Bright" => (100.0, 233.0),
            "Relax" => (56.0, 447.0),
            _ => (5.0, 500.0),
        };
        let group = home.groups.iter().find(|g| g.id == scene.group);
        if let Some(service) = group.map(|g| g.service.clone()) {
            let change = Change {
                on: Some(true),
                brightness: Some(brightness),
                mirek: Some(mirek),
                xy: None,
            };
            home.apply(&Target::Group(service), &change);
        }
        Ok(())
    }

    fn listen(&self, _: &mut dyn FnMut(Vec<Value>)) -> Result<()> {
        loop {
            std::thread::park(); // nobody else switches demo lamps
        }
    }
}
