use anyhow::{Result, anyhow};
use colored::Colorize;
use mlua::{Lua, LuaSerdeExt};

use crate::{cmd, pkg};

/// Refuses the build options a test run would ignore: it runs the recipe on
/// this machine, which someone asking for isolation must not find out later.
///
/// # Errors
///
/// Returns an error naming what is not supported.
pub fn check_options(args: &cmd::package::build::BuildCommand) -> Result<()> {
    if args.pure || args.method != "native" || args.image.is_some() {
        return Err(anyhow!(
            "zoi package test runs on this machine, without isolation. To \
             test in a sandbox, use zoi package build --test with --pure or \
             --method."
        ));
    }
    if args.platform.len() > 1 {
        return Err(anyhow!(
            "zoi package test takes a single platform, not {}.",
            args.platform.join(", ")
        ));
    }
    Ok(())
}

/// Runs tests for a Zoi package defined in a `.pkg.lua` file.
///
/// # Errors
///
/// Returns an error if an option is not supported, if the package file cannot
/// be parsed, if the build environment cannot be set up, or if the package
/// tests fail.
pub fn run(args: &cmd::package::build::BuildCommand) -> Result<()> {
    check_options(args)?;
    println!("Testing package from: {}", args.package_file.display());

    // `--platform` defaults to `current`, which names this machine's
    // platform rather than being one (SYSTEM.OS would read "current").
    let platform = match args.platform.first().map(String::as_str) {
        None | Some("current") => crate::pkg::utils::get_platform()?,
        Some("all") => {
            return Err(anyhow!(
                "zoi package test runs on this machine: use --platform \
                 current or name a single platform"
            ));
        }
        Some(p) => p.to_string()
    };

    let pkg_for_meta = pkg::lua::parser::parse_lua_package_for_platform(
        args.package_file.to_str().ok_or_else(|| {
            anyhow!(
                "Path contains invalid UTF-8 characters: {}",
                args.package_file.display()
            )
        })?,
        &platform,
        args.version_override.as_deref(),
        None,
        false
    )?;

    let version = if let Some(v) = &args.version_override {
        v.clone()
    } else {
        pkg::resolve::get_default_version(&pkg_for_meta, None)?
    };

    let Some(resolved_build_type) =
        crate::pkg::package::build::resolve_build_type(
            args.r#type.as_deref(),
            &pkg_for_meta.types,
            &pkg_for_meta.name
        )?
    else {
        println!(
            "{} Skipping tests for package '{}': no build types supported.",
            "::".bold().yellow(),
            pkg_for_meta.name
        );
        return Ok(());
    };

    let build_dir = pkg::package::scratch::ScratchDir::create(&format!(
        "zoi-test-{}-{platform}",
        pkg_for_meta.name
    ))?;
    let started = std::time::SystemTime::now();
    println!("Using build directory: {}", build_dir.path().display());
    let staging_dir = build_dir.path().join("staging");
    let pkg_lua_dir = args
        .package_file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let pkg_lua_dir_str = pkg_lua_dir.to_str().ok_or_else(|| {
        anyhow!("Could not get parent directory of package file")
    })?;

    let subs_to_test = if let Some(subs) = &args.sub {
        subs.clone()
    } else if let Some(subs) = &pkg_for_meta.sub_packages {
        subs.clone()
    } else {
        vec![String::new()]
    };

    let lua_code = std::fs::read_to_string(&args.package_file)?;
    // Built with the flags of a real build, debug information included.
    let keep_debug =
        crate::pkg::package::flags::keeps_debug(&pkg_for_meta, &platform);

    // As in a build, the declared sources are in place before prepare().
    let sources = crate::pkg::package::sources::fetch_and_place(
        &crate::pkg::package::sources::applicable(
            &pkg_for_meta,
            &platform,
            Some(resolved_build_type.as_str())
        ),
        &crate::pkg::package::sources::SourceOptions {
            pkg_lua_dir,
            build_dir: build_dir.path(),
            platform: &platform,
            build_type: Some(resolved_build_type.as_str()),
            quiet: false
        }
    )?;

    let source_date;

    // As in a build, prepare() and build() run once, without a sub-package
    // or staging directory; package() and test() then run per sub-package.
    {
        let lua = Lua::new();
        pkg::lua::functions::setup_lua_environment(
            &lua,
            &platform,
            Some(&version),
            args.package_file.to_str(),
            None,
            Some(build_dir.path().to_str().unwrap_or("")),
            None,
            None,
            Some(pkg_for_meta.scope),
            Some(resolved_build_type.as_str()),
            false
        )
        .map_err(|e| anyhow!(e.to_string()))?;
        crate::pkg::package::flags::apply(
            &lua,
            &args.package_file,
            &pkg_for_meta,
            &platform,
            build_dir.path(),
            keep_debug
        )?;
        crate::pkg::package::sources::expose(&lua, &sources)?;
        lua.load(&lua_code)
            .exec()
            .map_err(|e| anyhow!(e.to_string()))?;
        let lua_args =
            lua.create_table().map_err(|e| anyhow!(e.to_string()))?;

        let is_prep_quiet = pkg_for_meta.is_stage_quiet("prepare", false);
        zoi_lua::api::system::set_session_quiet(&lua, is_prep_quiet);
        if let Ok(prepare_fn) = lua.globals().get::<mlua::Function>("prepare") {
            if !is_prep_quiet {
                println!("Running prepare()...");
            }
            prepare_fn
                .call::<()>(lua_args.clone())
                .map_err(|e| anyhow!(e.to_string()))?;
        }

        source_date = crate::pkg::package::source_date::of_build(
            build_dir.path(),
            started
        )?;
        crate::pkg::package::source_date::export(&lua, source_date)?;

        let is_build_quiet = pkg_for_meta.is_stage_quiet("build", false);
        zoi_lua::api::system::set_session_quiet(&lua, is_build_quiet);
        if let Ok(build_fn) = lua.globals().get::<mlua::Function>("build") {
            if !is_build_quiet {
                println!("Running build()...");
            }
            build_fn
                .call::<()>(lua_args)
                .map_err(|e| anyhow!(e.to_string()))?;
        }
    }

    for sub_package in subs_to_test {
        // Each sub-package is tested against only the files it stages.
        if staging_dir.exists() {
            std::fs::remove_dir_all(&staging_dir)?;
        }
        std::fs::create_dir_all(&staging_dir)?;

        let sub_pkg_name = if sub_package.is_empty() {
            None
        } else {
            Some(sub_package.as_str())
        };

        if !sub_package.is_empty() {
            println!(
                "{} Testing sub-package: {}",
                "::".bold().blue(),
                sub_package.cyan()
            );
        }

        let lua = Lua::new();
        pkg::lua::functions::setup_lua_environment(
            &lua,
            &platform,
            Some(&version),
            args.package_file.to_str(),
            None,
            Some(build_dir.path().to_str().unwrap_or("")),
            Some(staging_dir.to_str().unwrap_or("")),
            sub_pkg_name,
            Some(pkg_for_meta.scope),
            Some(resolved_build_type.as_str()),
            false
        )
        .map_err(|e| anyhow!(e.to_string()))?;
        crate::pkg::package::flags::apply(
            &lua,
            &args.package_file,
            &pkg_for_meta,
            &platform,
            build_dir.path(),
            keep_debug
        )?;
        crate::pkg::package::source_date::export(&lua, source_date)?;
        crate::pkg::package::sources::expose(&lua, &sources)?;

        let pkg_table = lua
            .to_value(&pkg_for_meta)
            .map_err(|e| anyhow!(e.to_string()))?;
        lua.globals()
            .set("PKG", pkg_table)
            .map_err(|e| anyhow!(e.to_string()))?;

        lua.load(&lua_code)
            .exec()
            .map_err(|e| anyhow!(e.to_string()))?;

        let lua_args =
            lua.create_table().map_err(|e| anyhow!(e.to_string()))?;
        if !sub_package.is_empty() {
            lua_args
                .set("sub", sub_package.clone())
                .map_err(|e| anyhow!(e.to_string()))?;
        }

        let is_pkg_quiet = pkg_for_meta.is_stage_quiet("package", false);
        zoi_lua::api::system::set_session_quiet(&lua, is_pkg_quiet);
        if let Ok(package_fn) = lua.globals().get::<mlua::Function>("package") {
            if !is_pkg_quiet {
                println!("Running package()...");
            }
            package_fn
                .call::<()>(lua_args.clone())
                .map_err(|e| anyhow!(e.to_string()))?;
        }

        // package() only records zcp, zln, zchmod and the like; stage them
        // as a build does, so test() checks the files the package ships.
        let _attributes = crate::pkg::package::build::process_build_operations(
            &lua,
            &sub_package,
            pkg_lua_dir_str,
            build_dir.path(),
            &staging_dir,
            true
        )?;

        crate::pkg::package::build::run_test_function(
            &lua,
            lua_args,
            &args.package_file,
            &sub_package,
            &pkg_for_meta,
            false
        )?;
    }

    println!("{}", "All tests passed successfully.".green());
    Ok(())
}
