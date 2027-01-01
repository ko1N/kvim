use std::num::NonZeroU8;
use std::time::Duration;

use super::{
    COUNT_MAX, EditorSettings, IndentSettings, IndentWidth, LARGE_FILE_BYTES,
    NOTIFICATION_ROWS_MAX, PENDING_KEYS_MAX, RECOVERY_BYTES_MAX, SettingsError, ShiftWidth,
    SplitRatio,
};

fn cells(value: u8) -> NonZeroU8 {
    NonZeroU8::new(value).expect("the test value is not zero")
}

#[test]
fn a_shift_width_follows_the_tab_width_unless_it_names_cells() {
    assert_eq!(ShiftWidth::FollowTabWidth.resolve(cells(4)), cells(4));
    assert_eq!(ShiftWidth::FollowTabWidth.resolve(cells(8)), cells(8));
    assert_eq!(ShiftWidth::Cells(cells(2)).resolve(cells(8)), cells(2));
}

#[test]
fn the_language_width_wins_while_no_override_exists() {
    let settings = IndentSettings::default();
    assert_eq!(settings.indent_width, IndentWidth::FollowLanguage);
    assert_eq!(settings.indent_columns(Some(cells(2))), cells(2));
    assert_eq!(settings.indent_columns(Some(cells(4))), cells(4));
}

#[test]
fn a_buffer_without_a_language_takes_the_settings_width() {
    let settings = IndentSettings::default();
    assert_eq!(settings.indent_columns(None), cells(4));

    // The shift width is the settings width, so an explicit shift width
    // answers a buffer that no adapter serves.
    let shifted = IndentSettings {
        shift_width: ShiftWidth::Cells(cells(3)),
        ..IndentSettings::default()
    };
    assert_eq!(shifted.indent_columns(None), cells(3));
}

#[test]
fn an_explicit_override_beats_every_language() {
    let settings = IndentSettings {
        indent_width: IndentWidth::Cells(cells(8)),
        ..IndentSettings::default()
    };
    assert_eq!(settings.indent_columns(Some(cells(2))), cells(8));
    assert_eq!(settings.indent_columns(Some(cells(4))), cells(8));
    assert_eq!(settings.indent_columns(None), cells(8));
}

#[test]
fn split_ratio_rejects_values_outside_its_domain() {
    assert!(SplitRatio::new(f32::NAN).is_none());
    assert!(SplitRatio::new(f32::INFINITY).is_none());
    assert!(SplitRatio::new(0.0).is_none());
    assert!(SplitRatio::new(-1.0).is_none());
}

#[test]
fn settings_realization_rejects_invalid_public_numeric_bounds() {
    for settings in [
        EditorSettings {
            files: super::FileSettings {
                large_file_bytes: LARGE_FILE_BYTES + 1,
                ..super::FileSettings::default()
            },
            ..EditorSettings::default()
        },
        EditorSettings {
            input: super::InputSettings {
                count_max: COUNT_MAX + 1,
                ..super::InputSettings::default()
            },
            ..EditorSettings::default()
        },
        EditorSettings {
            input: super::InputSettings {
                pending_keys_max: PENDING_KEYS_MAX + 1,
                ..super::InputSettings::default()
            },
            ..EditorSettings::default()
        },
        EditorSettings {
            notifications: super::NotificationSettings {
                rows_max: NOTIFICATION_ROWS_MAX + 1,
                ..super::NotificationSettings::default()
            },
            ..EditorSettings::default()
        },
        EditorSettings {
            windows: super::WindowSettings {
                min_window_width_cells: 0,
                ..super::WindowSettings::default()
            },
            ..EditorSettings::default()
        },
    ] {
        assert!(matches!(
            settings.realize(),
            Err(SettingsError::InvalidBound { .. } | SettingsError::ZeroBound { .. })
        ));
    }
}

#[test]
fn settings_realization_rejects_invalid_recovery_limits() {
    for files in [
        super::FileSettings {
            recovery_max_bytes: RECOVERY_BYTES_MAX + 1,
            ..super::FileSettings::default()
        },
        super::FileSettings {
            large_file_bytes: LARGE_FILE_BYTES - 1,
            recovery_max_bytes: LARGE_FILE_BYTES,
            ..super::FileSettings::default()
        },
    ] {
        let settings = EditorSettings {
            files,
            ..EditorSettings::default()
        };
        assert!(matches!(
            settings.realize(),
            Err(SettingsError::InvalidBound {
                field: "files.recovery_max_bytes",
                ..
            })
        ));
    }
}

#[test]
fn settings_realization_rejects_zero_timing_bounds() {
    let settings = EditorSettings {
        input: super::InputSettings {
            which_key_delay: Duration::ZERO,
            ..super::InputSettings::default()
        },
        ..EditorSettings::default()
    };
    assert!(matches!(
        settings.realize(),
        Err(SettingsError::ZeroDuration {
            field: "input.which_key_delay"
        })
    ));
}

#[test]
fn settings_realization_rejects_only_zero_mouse_values() {
    let zero_rows = EditorSettings {
        mouse: super::MouseSettings {
            scroll_rows: 0,
            ..super::MouseSettings::default()
        },
        ..EditorSettings::default()
    };
    assert_eq!(
        zero_rows.realize(),
        Err(SettingsError::ZeroBound {
            field: "mouse.scroll_rows"
        })
    );
    let zero_interval = EditorSettings {
        mouse: super::MouseSettings {
            double_click_interval: Duration::ZERO,
            ..super::MouseSettings::default()
        },
        ..EditorSettings::default()
    };
    assert_eq!(
        zero_interval.realize(),
        Err(SettingsError::ZeroDuration {
            field: "mouse.double_click_interval"
        })
    );
    // Neovim accepts each value of `mousescroll` and `mousetime`, so kvim
    // holds no maximum for either setting.
    let largest = EditorSettings {
        mouse: super::MouseSettings {
            scroll_rows: u16::MAX,
            double_click_interval: Duration::MAX,
        },
        ..EditorSettings::default()
    };
    assert_eq!(largest.realize(), Ok(largest));
}

#[test]
fn the_pending_key_maximum_is_the_neovim_mapping_length() {
    assert_eq!(PENDING_KEYS_MAX, 50);
    let settings = EditorSettings::default();
    assert_eq!(settings.input.pending_keys_max, PENDING_KEYS_MAX);
    let above = EditorSettings {
        input: super::InputSettings {
            pending_keys_max: PENDING_KEYS_MAX + 1,
            ..super::InputSettings::default()
        },
        ..EditorSettings::default()
    };
    assert_eq!(
        above.realize(),
        Err(SettingsError::InvalidBound {
            field: "input.pending_keys_max",
            max: 50,
            actual: 51,
        })
    );
}

#[test]
fn default_settings_realize_without_changes() {
    let settings = EditorSettings::default();
    assert_eq!(settings.realize(), Ok(settings));
}

#[test]
fn every_change_layer_is_on_by_default() {
    let changes = EditorSettings::default().changes;
    assert!(changes.commit_marks);
    assert!(changes.incoming_highlights);
    assert!(changes.follow_opens_files);
}
