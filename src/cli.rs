//! Commands, pairing and start of the interface.

use std::io::{BufRead, IsTerminal, Write};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};

use crate::color;
use crate::config::{self, Config, Key, KeyStore};
use crate::demo::Demo;
use crate::discover;
use crate::hue::{Bridge, HueBridge, Pairing, SendError};
use crate::model::{Change, GroupKind, Home, Look, Target};

#[derive(Parser)]
#[command(version, about, after_help = "Without a command the interface opens.")]
struct Args {
    /// Use a made-up home instead of a real bridge
    #[arg(long, global = true)]
    demo: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Connect to your Hue Bridge (press its button when asked)
    Pair {
        /// Address of the bridge, if the search does not find it
        #[arg(long)]
        ip: Option<IpAddr>,
        /// Read an existing key from standard input instead of creating one
        #[arg(long)]
        key_stdin: bool,
    },
    /// Show rooms, lights and scenes
    List {
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Switch on a room or light ("all" for everything)
    On { name: String },
    /// Switch off a room or light
    Off { name: String },
    /// Switch a room or light to the other state
    Toggle { name: String },
    /// Set brightness and colour: huetui set Kitchen 40% warm
    Set {
        name: String,
        /// 40%, 2700K, warm, neutral, cool, candle, red, "#ff8800" ...
        #[arg(required = true)]
        values: Vec<String>,
    },
    /// Activate a scene of a room: huetui scene Kitchen Relax
    Scene { room: String, scene: String },
    /// Remove key and settings from this device
    Forget,
}

pub fn run() -> Result<()> {
    let args = Args::parse();
    match &args.command {
        Some(Command::Pair { ip, key_stdin }) => return pair(*ip, *key_stdin).map(drop),
        Some(Command::Forget) => return forget(),
        _ => {}
    }
    let (bridge, home): (Arc<dyn Bridge>, Home) = if args.demo {
        let demo = Demo::default();
        let home = demo.home()?;
        (Arc::new(demo), home)
    } else {
        let config = match Config::load()? {
            Some(config) => config,
            None if args.command.is_none() && std::io::stdin().is_terminal() => pair(None, false)?,
            None => bail!("no bridge connected yet, run: huetui pair"),
        };
        let (bridge, home) = open(config)?;
        (Arc::new(bridge), home)
    };
    let bridge_ref = bridge.as_ref();
    match args.command {
        None => crate::tui::run(bridge, home),
        Some(Command::List { json }) => list(&home, json),
        Some(Command::On { name }) => switch(bridge_ref, &home, &name, |_| true),
        Some(Command::Off { name }) => switch(bridge_ref, &home, &name, |_| false),
        Some(Command::Toggle { name }) => switch(bridge_ref, &home, &name, |look| !look.on),
        Some(Command::Set { name, values }) => {
            let (target, look, _) = home.find(&name).map_err(|e| anyhow!(e))?;
            send(bridge_ref, &target, &parse_values(&values, look)?)
        }
        Some(Command::Scene { room, scene }) => recall(bridge_ref, &home, &room, &scene),
        Some(Command::Pair { .. } | Command::Forget) => unreachable!("handled above"),
    }
}

/// Connect; if the bridge got a new address, find it by its ID.
fn open(mut config: Config) -> Result<(HueBridge, Home)> {
    let key = config.key()?;
    let bridge = HueBridge::connect(config.address, &config.bridge_id, key.clone())?;
    let error = match bridge.home() {
        Ok(home) => return Ok((bridge, home)),
        Err(error) => error,
    };
    let found = discover::bridges(Duration::from_secs(4), Some(&config.bridge_id));
    let found = found.unwrap_or_default().into_iter();
    let moved = found
        .filter(|b| b.id.eq_ignore_ascii_case(&config.bridge_id))
        .find(|b| b.address != config.address);
    let Some(moved) = moved else {
        return Err(error);
    };
    let bridge = HueBridge::connect(moved.address, &config.bridge_id, key)?;
    let home = bridge.home()?;
    config.address = moved.address;
    config.save()?;
    Ok((bridge, home))
}

fn ask(question: &str) -> Result<String> {
    print!("{question} ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line)? == 0 {
        bail!("cancelled");
    }
    Ok(line.trim().to_owned())
}

fn pair(ip: Option<IpAddr>, key_stdin: bool) -> Result<Config> {
    let (address, expected) = match ip {
        Some(ip) => (ip, None),
        None => {
            println!("Looking for a Hue Bridge in your network ...");
            let found = discover::bridges(Duration::from_secs(4), None).unwrap_or_default();
            match found.as_slice() {
                [] if key_stdin => bail!("no bridge found, add --ip <address>"),
                [] => {
                    println!("None found. The Hue app shows the address under bridge settings.");
                    let text = ask("Address of the bridge:")?;
                    (text.parse().context("this is not an IP address")?, None)
                }
                [one] => (one.address, Some(one.id.clone())),
                _ if key_stdin => bail!("several bridges found, add --ip <address>"),
                many => {
                    for (i, b) in many.iter().enumerate() {
                        println!("  {}  {}  (ID {})", i + 1, b.address, b.id);
                    }
                    let n: usize = ask("Which one?")?.parse().context("not a number")?;
                    let chosen = n.checked_sub(1).and_then(|i| many.get(i));
                    let chosen = chosen.context("no such bridge")?;
                    (chosen.address, Some(chosen.id.clone()))
                }
            }
        }
    };
    let pairing = Pairing::new(address, expected.as_deref())?;
    let bridge_id = pairing.identify()?;
    println!("Found a genuine Hue Bridge at {address}.");

    let key = if key_stdin {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        Key::new(&line)?
    } else {
        println!("Press the round button on the bridge (waiting 60 seconds) ...");
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(key) = pairing.request_key()? {
                break key;
            }
            if Instant::now() > deadline {
                bail!("the button was not pressed, please try again");
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    };
    HueBridge::connect(address, &bridge_id, key.clone())?
        .home()
        .context("the key does not work")?;

    let key_store = match config::store_in_keychain(&bridge_id, &key) {
        Ok(()) => {
            config::remove_key_file()?;
            println!("Key saved in the system keychain.");
            KeyStore::Keychain
        }
        Err(error) => {
            println!("The system keychain is not available ({error}).");
            if key_stdin {
                bail!("key not saved; run 'huetui pair' without --key-stdin to choose a file");
            }
            let answer = ask("Save the key in a file only you can read? [y/N]")?;
            if !matches!(answer.to_lowercase().as_str(), "y" | "yes" | "j" | "ja") {
                bail!("key not saved");
            }
            let path = config::store_in_file(&key)?;
            println!("Key saved in {}.", path.display());
            KeyStore::File
        }
    };
    let config = Config {
        bridge_id,
        address,
        key_store,
    };
    config.save()?;
    println!("Connected. Start with: huetui");
    Ok(config)
}

fn forget() -> Result<()> {
    let Some(config) = Config::load()? else {
        println!("Nothing saved on this device.");
        return Ok(());
    };
    config.forget()?;
    println!("Key and settings removed from this device.");
    println!(
        "To revoke the key on the bridge too, remove \"huetui\" in your Hue account's app list."
    );
    Ok(())
}

fn describe(look: &Look) -> String {
    match (look.on, look.brightness) {
        (false, _) => "off".into(),
        (true, Some(brightness)) => format!("{brightness:.0}%"),
        (true, None) => "on".into(),
    }
}

fn list(home: &Home, json: bool) -> Result<()> {
    let mut out = std::io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut out, home)?;
        writeln!(out)?;
        return Ok(());
    }
    for group in home.groups.iter().filter(|g| g.kind != GroupKind::Home) {
        writeln!(out, "{}  {}", group.name, describe(&group.look))?;
        for light in home.lights.iter().filter(|l| group.lights.contains(&l.id)) {
            let state = if light.reachable {
                describe(&light.look)
            } else {
                "unreachable".into()
            };
            writeln!(out, "  {}  {state}", light.name)?;
        }
        let scenes = home.scenes.iter().filter(|s| s.group == group.id);
        let scenes: Vec<_> = scenes.map(|s| s.name.as_str()).collect();
        if !scenes.is_empty() {
            writeln!(out, "  Scenes: {}", scenes.join(", "))?;
        }
    }
    Ok(())
}

/// Send once, waiting a moment if the bridge is busy.
fn patiently(mut action: impl FnMut() -> Result<(), SendError>) -> Result<()> {
    for _ in 0..4 {
        match action() {
            Err(SendError::Busy) => std::thread::sleep(Duration::from_millis(500)),
            other => return other.map_err(Into::into),
        }
    }
    bail!("the bridge is busy, try again in a moment")
}

fn send(bridge: &dyn Bridge, target: &Target, change: &Change) -> Result<()> {
    patiently(|| bridge.change(target, change))
}

fn switch(bridge: &dyn Bridge, home: &Home, name: &str, on: fn(&Look) -> bool) -> Result<()> {
    let (target, look, _) = home.find(name).map_err(|e| anyhow!(e))?;
    send(bridge, &target, &Change::on(on(look)))
}

fn recall(bridge: &dyn Bridge, home: &Home, room: &str, scene: &str) -> Result<()> {
    let (target, _, name) = home.find(room).map_err(|e| anyhow!(e))?;
    let Target::Group(service) = target else {
        bail!("\"{name}\" is a light; scenes belong to rooms");
    };
    let group = home.groups.iter().find(|g| g.service == service);
    let group = group.context("room not found")?;
    let wanted = scene.to_lowercase();
    let scenes = || home.scenes.iter().filter(|s| s.group == group.id);
    let hit = scenes()
        .find(|s| s.name.to_lowercase() == wanted)
        .or_else(|| scenes().find(|s| s.name.to_lowercase().contains(&wanted)))
        .with_context(|| format!("{name} has no scene \"{scene}\""))?;
    patiently(|| bridge.recall(&hit.id))
}

fn parse_values(values: &[String], look: &Look) -> Result<Change> {
    let mut change = Change::on(true);
    for value in values {
        let lower = value.to_lowercase();
        let kelvin = match lower.as_str() {
            "candle" | "kerze" => Some(2000.0),
            "warm" => Some(2700.0),
            "neutral" => Some(4000.0),
            "cool" | "cold" | "kalt" => Some(6500.0),
            _ => match lower.strip_suffix('k').map(str::parse::<f64>) {
                Some(Ok(k)) if (1000.0..=12_000.0).contains(&k) => Some(k),
                Some(Ok(_)) => bail!("{value}: white tones go from 2000K to 6500K"),
                _ => None,
            },
        };
        if let Some(percent) = lower.strip_suffix('%') {
            let percent: f64 = percent.parse().ok().context("brightness looks like 40%")?;
            if !(0.0..=100.0).contains(&percent) {
                bail!("brightness goes from 0% to 100%");
            }
            if percent == 0.0 {
                return Ok(Change::on(false));
            }
            if look.brightness.is_none() {
                bail!("this one cannot be dimmed");
            }
            change.brightness = Some(percent);
        } else if let Some(kelvin) = kelvin {
            if !look.has_white {
                bail!("this one has no white tones");
            }
            (change.mirek, change.xy) = (Some(color::kelvin_to_mirek(kelvin)), None);
        } else if let Some(rgb) = color::parse(value) {
            if !look.has_color {
                bail!("this one has no colours");
            }
            (change.xy, change.mirek) = (Some(color::rgb_to_xy(rgb)), None);
        } else {
            bail!("\"{value}\" not understood; try 40%, warm, 2700K, red or \"#ff8800\"");
        }
    }
    Ok(change)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(text: &[&str]) -> Result<Change> {
        let look = Look {
            brightness: Some(50.0),
            has_white: true,
            has_color: true,
            ..Look::default()
        };
        let text: Vec<String> = text.iter().map(|s| s.to_string()).collect();
        parse_values(&text, &look)
    }

    #[test]
    fn understands_set_values() {
        let change = values(&["40%", "2700K"]).unwrap();
        assert_eq!(change.brightness, Some(40.0));
        assert_eq!(change.body()["color_temperature"]["mirek"], 370);
        assert!(values(&["warm", "red"]).unwrap().mirek.is_none());
        assert_eq!(values(&["0%"]).unwrap(), Change::on(false));
        for bad in ["140%", "NaN%", "-5%", "99K", "quickly"] {
            assert!(values(&[bad]).is_err(), "{bad}");
        }
    }

    #[test]
    fn arguments_are_consistent() {
        use clap::CommandFactory;
        Args::command().debug_assert();
    }
}
