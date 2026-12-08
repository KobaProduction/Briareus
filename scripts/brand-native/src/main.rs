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
    let action = args.first().context(
        "Use one of: palettes, build [--config], frontend [--check] [--config], compose --icon --output"
    )?;
    let mut config = brand().join("build.json");
    let mut icon: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut theme = "marble";
    let mut frame = "ornate";
    let mut scale = 1.0;
    let mut check = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--check" => check = true,
            "--config" => {
                i += 1;
                config = PathBuf::from(args.get(i).context("--config requires a path")?);
            }
            "--icon" => {
                i += 1;
                icon = Some(PathBuf::from(args.get(i).context("--icon requires path")?));
            }
            "--output" => {
                i += 1;
                output = Some(PathBuf::from(
                    args.get(i).context("--output requires path")?,
                ));
            }
            "--theme" => {
                i += 1;
                theme = args.get(i).context("--theme requires a value")?;
            }
            "--frame" => {
                i += 1;
                frame = args.get(i).context("--frame requires a value")?;
            }
            "--scale" => {
                i += 1;
                scale = args
                    .get(i)
                    .context("--scale requires number")?
                    .parse::<f64>()?;
            }
            value => bail!("Unknown brand argument: {value}"),
        }
        i += 1;
    }
    match action.as_str() {
        "palettes" => {
            ensure!(args.len() == 1, "palettes accepts no extra arguments");
            export_palettes(&brand())?;
        }
        "build" => {
            ensure!(
                icon.is_none() && output.is_none() && !check,
                "build accepts only --config"
            );
            build_all(&config)?;
        }
        "frontend" => {
            ensure!(
                icon.is_none() && output.is_none(),
                "frontend accepts only --config and --check"
            );
            sync_frontend_services(&config, check)?;
        }
        "compose" => {
            ensure!(frame == "ornate", "Unknown frame {frame}");
            ensure!(
                ["marble", "bronze"].contains(&theme),
                "Unknown theme {theme}"
            );
            compose(
                Path::new(icon.as_ref().context("compose --icon is required")?),
                Path::new(output.as_ref().context("compose --output is required")?),
                ComposeOptions {
                    theme,
                    scale,
                    ..Default::default()
                },
            )?;
        }
        name => bail!("Unknown brand action: {name}"),
    }
    Ok(())
}
