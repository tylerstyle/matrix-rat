use crate::action::Action;
use crate::app::App;
use crate::app::tests::{test_probes, themes_in};
use crate::config::Config;
use crate::theme::{ColorScheme, DEFAULT_LIGHT_THEME, DEFAULT_THEME, Theme};

/// A theme that cannot be read at start leaves the default one, which is brought down
/// to the 256-colour palette where the terminal shows no more, as a loaded one is.
#[test]
fn the_default_theme_kept_at_start_is_brought_down_to_256_colours() {
    use crate::theme::Role;
    use ratatui::style::Color;
    let rgb = |theme: &Theme| {
        Role::ALL.iter().any(|&role| {
            let style = theme.style(role);
            matches!(style.fg, Some(Color::Rgb(..))) || matches!(style.bg, Some(Color::Rgb(..)))
        })
    };
    assert!(rgb(&Theme::builtin(DEFAULT_THEME).unwrap()));
    let config = Config {
        theme: "not-there".into(),
        ..Config::default()
    };
    let app = App::new_in_scheme(
        &config,
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes {
            truecolor: Some(false),
            no_color: Some(false),
            ..Default::default()
        }),
        None,
        ColorScheme::Dark,
    );
    assert_eq!(app.theme.name, DEFAULT_THEME);
    assert!(app.toast.as_ref().unwrap().0.contains("not-there"));
    assert!(!rgb(&app.theme));
}

#[test]
fn theme_file_changes_are_picked_up() {
    let dir = std::env::temp_dir().join(format!("matrix-rat-themes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let config = Config {
        theme: "generated".into(),
        ..Config::default()
    };
    // The generator has not run yet: the app starts on the default theme.
    let mut app = App::new(&config, dir.clone(), None);
    assert_eq!(app.theme.name, DEFAULT_THEME);
    let rev = app.theme_rev;

    std::fs::write(
        dir.join("generated.toml"),
        "[palette]\nprimary = \"#010203\"\n",
    )
    .unwrap();
    app.reload_theme();
    assert_eq!(app.theme.name, "generated");
    assert!(app.theme_rev > rev);
    assert_eq!(
        app.theme.style(crate::theme::Role::BorderFocused).fg,
        Some(app.theme.color(1, 2, 3))
    );

    // New colours under the same name are applied; a broken file keeps the old
    // theme and says so.
    std::fs::write(
        dir.join("generated.toml"),
        "[palette]\nprimary = \"#040506\"\n",
    )
    .unwrap();
    app.reload_theme();
    assert_eq!(
        app.theme.style(crate::theme::Role::BorderFocused).fg,
        Some(app.theme.color(4, 5, 6))
    );
    // The theme vanishing for a moment (a generator rewriting it) is not an error.
    app.toast = None;
    std::fs::remove_file(dir.join("generated.toml")).unwrap();
    app.reload_theme();
    assert!(app.toast.is_none());
    assert_eq!(app.theme.name, "generated");

    // A changed `theme` setting in the config file is followed.
    // Lives next to the themes directory, not inside it.
    let config_file = dir.with_extension("config.toml");
    std::fs::write(&config_file, "theme = \"terminal\"\n").unwrap();
    app.set_config_file(&config_file);
    app.reload_theme();
    assert_eq!(app.theme.name, "terminal");
    // F3 moves on from the theme in use, and finds newly written themes.
    std::fs::write(dir.join("zz-new.toml"), "[palette]\n").unwrap();
    app.perform(Action::CycleTheme);
    assert_eq!(app.theme.name, "zz-new");
    std::fs::write(&config_file, "theme = \"generated\"\n").unwrap();
    app.reload_theme();
    std::fs::write(
        dir.join("generated.toml"),
        "[palette]\nprimary = \"#040506\"\n",
    )
    .unwrap();
    app.reload_theme();
    assert_eq!(app.theme.name, "generated");

    app.toast = None;
    std::fs::write(dir.join("generated.toml"), "[palette\n").unwrap();
    app.reload_theme();
    assert_eq!(
        app.theme.style(crate::theme::Role::BorderFocused).fg,
        Some(app.theme.color(4, 5, 6))
    );
    assert!(app.toast.is_some());
    let _ = std::fs::remove_file(config_file);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn paired_themes_follow_scheme_changes_and_f3_updates_active_slot() {
    let nanos = crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-theme-pair-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let themes_dir = dir.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();
    let names = Theme::available(&crate::storage::FsStorage::default().with_themes(&themes_dir));
    let dark_name = names
        .iter()
        .find(|n| *n != "terminal")
        .cloned()
        .expect("built-in non-terminal theme");
    let light_name = names
        .iter()
        .find(|n| *n != "terminal" && *n != &dark_name)
        .cloned()
        .expect("second built-in theme");

    let file = dir.join("config.toml");
    std::fs::write(
        &file,
        format!(
            "theme = \"terminal\"\ntheme_dark = \"{dark_name}\"\ntheme_light = \"{light_name}\"\n"
        ),
    )
    .unwrap();
    let cfg = Config::load(&file).unwrap();

    let mut app = App::new_in_scheme(
        &cfg,
        themes_in(themes_dir),
        test_probes(),
        None,
        ColorScheme::Dark,
    );
    app.set_config_file(&file);
    assert_eq!(app.color_scheme, ColorScheme::Dark);
    assert_eq!(app.theme.name, dark_name);
    assert_eq!(app.wanted_theme, dark_name);

    // Live switch to Light picks the paired light theme.
    app.dirty = false;
    app.on_color_scheme(ColorScheme::Light);
    assert_eq!(app.color_scheme, ColorScheme::Light);
    assert_eq!(app.theme.name, light_name);
    assert!(app.dirty);

    // F3 / Setting::Theme updates only the active Light slot, preserving Dark and base.
    app.step_theme(1);
    let updated_light = app.theme.name.clone();
    assert_ne!(updated_light, light_name);
    let saved = Config::load(&file).unwrap();
    assert_eq!(saved.theme, "terminal");
    assert_eq!(saved.theme_dark.as_deref(), Some(dark_name.as_str()));
    assert_eq!(saved.theme_light.as_deref(), Some(updated_light.as_str()));

    // Live switches bounce cleanly between dark_name and updated_light.
    app.on_color_scheme(ColorScheme::Dark);
    assert_eq!(app.theme.name, dark_name);
    app.on_color_scheme(ColorScheme::Light);
    assert_eq!(app.theme.name, updated_light);

    // The theme of the other scheme, or the pair alone, changes: what a browser's page
    // keeps for its next start follows, so the revision moves with the theme in use
    // staying.
    let (rev, kept) = (app.theme_rev(), app.page_colors_in(ColorScheme::Dark));
    app.step_slot_theme(ColorScheme::Dark, 1);
    assert_eq!(app.theme.name, updated_light);
    assert_ne!(app.page_colors_in(ColorScheme::Dark), kept);
    assert!(app.theme_rev() > rev);
    let rev = app.theme_rev();
    app.base_theme = updated_light.clone();
    app.toggle_theme_pairing();
    assert!(!app.has_theme_pair());
    assert_eq!(app.theme.name, updated_light);
    assert!(app.theme_rev() > rev);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn unpaired_theme_ignores_live_scheme_changes() {
    let nanos = crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-theme-unpaired-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let themes_dir = dir.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();
    let file = dir.join("config.toml");

    std::fs::write(&file, "theme = \"terminal\"\n").unwrap();
    let cfg = Config::load(&file).unwrap();
    let mut term_app = App::new_in_scheme(
        &cfg,
        themes_in(themes_dir.clone()),
        test_probes(),
        None,
        ColorScheme::Dark,
    );
    term_app.set_config_file(&file);
    assert_eq!(term_app.theme.name, "terminal");
    term_app.on_color_scheme(ColorScheme::Light);
    assert_eq!(term_app.color_scheme, ColorScheme::Light);
    assert_eq!(term_app.theme.name, "terminal");
    assert_eq!(term_app.wanted_theme, "terminal");

    // What a browser's page keeps for its next start: the theme on screen for the
    // scheme it is in, for the other one the theme that would take over.
    let colors = |name: &str| Theme::builtin(name).unwrap().page_colors();
    let mut page_app = App::new_in_scheme(
        &Config::default(),
        themes_in(themes_dir.clone()),
        test_probes(),
        None,
        ColorScheme::Dark,
    );
    for scheme in [ColorScheme::Dark, ColorScheme::Light, ColorScheme::Dark] {
        page_app.on_color_scheme(scheme);
        let kept = |scheme| page_app.page_colors_in(scheme);
        assert_eq!(kept(ColorScheme::Dark), Some(colors(DEFAULT_THEME)));
        assert_eq!(kept(ColorScheme::Light), Some(colors(DEFAULT_LIGHT_THEME)));
        assert_eq!(kept(scheme), Some(page_app.page_colors()));
    }
    // One theme for both, and one that cannot be read.
    page_app.base_theme = DEFAULT_LIGHT_THEME.to_owned();
    page_app.set_theme(DEFAULT_LIGHT_THEME);
    for scheme in [ColorScheme::Dark, ColorScheme::Light] {
        let kept = page_app.page_colors_in(scheme);
        assert_eq!(kept, Some(colors(DEFAULT_LIGHT_THEME)));
    }
    page_app.theme_light = Some("not there".to_owned());
    assert_eq!(page_app.page_colors_in(ColorScheme::Light), None);

    // A generator theme name that has not been written yet keeps waiting across scheme switches
    // and still writes to `theme` when cycled while unpaired.
    let gen_file = dir.join("gen.toml");
    std::fs::write(&gen_file, "theme = \"generated\"\n").unwrap();
    let gen_cfg = Config::load(&gen_file).unwrap();
    let mut gen_app = App::new_in_scheme(
        &gen_cfg,
        themes_in(themes_dir),
        test_probes(),
        None,
        ColorScheme::Dark,
    );
    gen_app.set_config_file(&gen_file);
    assert_eq!(gen_app.wanted_theme, "generated");
    gen_app.on_color_scheme(ColorScheme::Light);
    assert_eq!(gen_app.wanted_theme, "generated");
    gen_app.step_theme(1);
    let reloaded = Config::load(&gen_file).unwrap();
    assert_eq!(reloaded.theme, gen_app.wanted_theme);
    assert!(reloaded.theme_dark.is_none());
    // From a name not in the list, F3 lands on the first theme, rat-dark; chosen while
    // light, it is kept with `theme_light` (else it would turn into rat-light).
    assert_eq!(gen_app.wanted_theme, DEFAULT_THEME);
    assert_eq!(reloaded.theme_light.as_deref(), Some(DEFAULT_THEME));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn rat_dark_turns_into_rat_light_in_light_mode_unless_told_otherwise() {
    let nanos = crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-theme-default-pair-{}-{nanos}",
        std::process::id()
    ));
    let themes_dir = dir.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();
    let app_for = |config: &str, scheme: ColorScheme| {
        let file = dir.join("config.toml");
        std::fs::write(&file, config).unwrap();
        let cfg = Config::load(&file).unwrap();
        let mut app = App::new_in_scheme(
            &cfg,
            themes_in(themes_dir.clone()),
            test_probes(),
            None,
            scheme,
        );
        app.set_config_file(&file);
        (app, file)
    };

    // Nothing said: rat-dark, and rat-light while light, also when it changes live.
    let (mut app, _) = app_for("", ColorScheme::Light);
    assert_eq!(app.theme.name, "rat-light");
    app.on_color_scheme(ColorScheme::Dark);
    assert_eq!(app.theme.name, "rat-dark");
    app.on_color_scheme(ColorScheme::Light);
    assert_eq!(app.theme.name, "rat-light");

    // rat-dark named: the same.
    let (app, _) = app_for("theme = \"rat-dark\"\n", ColorScheme::Light);
    assert_eq!(app.theme.name, "rat-light");

    // Another theme, or `theme_light`, wins.
    let (app, _) = app_for("theme = \"gruvbox-dark\"\n", ColorScheme::Light);
    assert_eq!(app.theme.name, "gruvbox-dark");
    let (app, _) = app_for("theme_light = \"solarized-light\"\n", ColorScheme::Light);
    assert_eq!(app.theme.name, "solarized-light");

    // rat-dark chosen while light stays, then and after a restart.
    let (mut app, file) = app_for("theme = \"nord\"\n", ColorScheme::Light);
    app.apply_theme("rat-dark".to_owned());
    assert_eq!(app.theme.name, "rat-dark");
    let saved = Config::load(&file).unwrap();
    assert_eq!(saved.theme, "rat-dark");
    assert_eq!(saved.theme_light.as_deref(), Some("rat-dark"));
    let cfg = Config::load(&file).unwrap();
    let again = App::new_in_scheme(
        &cfg,
        themes_in(themes_dir.clone()),
        test_probes(),
        None,
        ColorScheme::Light,
    );
    assert_eq!(again.theme.name, "rat-dark");

    // Chosen while dark, it pairs as before: nothing extra is saved.
    let (mut app, file) = app_for("theme = \"nord\"\n", ColorScheme::Dark);
    app.apply_theme("rat-dark".to_owned());
    assert!(Config::load(&file).unwrap().theme_light.is_none());
    app.on_color_scheme(ColorScheme::Light);
    assert_eq!(app.theme.name, "rat-light");

    let _ = std::fs::remove_dir_all(dir);
}
