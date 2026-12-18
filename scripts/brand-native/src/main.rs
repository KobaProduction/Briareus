use anyhow::{Context, Result, bail, ensure};
use briareus_brand::{
    ComposeOptions, brand, build_all, compose, export_palettes, sync_frontend_services,
};
use std::path::{Path, PathBuf};

fn main() {
    if let Err(err) = run() {
        eprintln!("briareus-brand: {err:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (action, flags) = args.split_first().context(
        "Use one of: palettes, build [--config], frontend [--check] [--config], compose --icon --output"
    )?;
    let options = Options::parse(flags)?;
    match action.as_str() {
        "palettes" => {
            ensure!(flags.is_empty(), "palettes accepts no extra arguments");
            export_palettes(&brand())
        }
        "build" => options.build(),
        "frontend" => options.frontend(),
        "compose" => options.compose(),
        name => bail!("Unknown brand action: {name}"),
    }
}

struct Options<'a> {
    config: PathBuf,
    icon: Option<&'a Path>,
    output: Option<&'a Path>,
    theme: &'a str,
    frame: &'a str,
    scale: f64,
    check: bool,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            config: brand().join("build.json"),
            icon: None,
            output: None,
            theme: "marble",
            frame: "ornate",
            scale: 1.0,
            check: false,
        }
    }
}

impl<'a> Options<'a> {
    fn parse(flags: &'a [String]) -> Result<Self> {
        let mut options = Self::default();
        let mut values = flags.iter().map(String::as_str);
        while let Some(flag) = values.next() {
            options.apply(flag, &mut values)?;
        }
        Ok(options)
    }

    fn apply(&mut self, flag: &str, values: &mut impl Iterator<Item = &'a str>) -> Result<()> {
        let mut next = |message: &'static str| values.next().context(message);
        match flag {
            "--check" => self.check = true,
            "--config" => self.config = next("--config requires a path")?.into(),
            "--icon" => self.icon = Some(Path::new(next("--icon requires path")?)),
            "--output" => self.output = Some(Path::new(next("--output requires path")?)),
            "--theme" => self.theme = next("--theme requires a value")?,
            "--frame" => self.frame = next("--frame requires a value")?,
            "--scale" => self.scale = next("--scale requires number")?.parse()?,
            value => bail!("Unknown brand argument: {value}"),
        }
        Ok(())
    }

    fn build(&self) -> Result<()> {
        ensure!(
            self.icon.is_none() && self.output.is_none() && !self.check,
            "build accepts only --config"
        );
        build_all(&self.config)?;
        Ok(())
    }

    fn frontend(&self) -> Result<()> {
        ensure!(
            self.icon.is_none() && self.output.is_none(),
            "frontend accepts only --config and --check"
        );
        sync_frontend_services(&self.config, self.check)?;
        Ok(())
    }

    fn compose(&self) -> Result<()> {
        ensure!(self.frame == "ornate", "Unknown frame {}", self.frame);
        ensure!(
            ["marble", "bronze"].contains(&self.theme),
            "Unknown theme {}",
            self.theme
        );
        let options = ComposeOptions {
            theme: self.theme,
            scale: self.scale,
            ..Default::default()
        };
        compose(
            self.icon.context("compose --icon is required")?,
            self.output.context("compose --output is required")?,
            options,
        )
    }
}
