use super::{
    machine::MACHINE_SCHEMA_VERSION,
    params::{
        FadeParams, Preset, QcParams, VoiceParams, MAX_FADE_MS, MAX_PAUSE_SECONDS, MIN_FADE_MS,
        MIN_LONG_WAIT_SECONDS, PROFILE_SCHEMA_VERSION, WORK_SCHEMA_VERSION,
    },
};
use serde_json::{json, Value};

pub fn machine_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "additionalProperties": false,
        "required": ["schema"],
        "properties": {
            "schema": { "const": MACHINE_SCHEMA_VERSION },
            "paths": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "ffmpeg": { "type": "string", "minLength": 1 },
                    "soundcraft": { "type": "string", "minLength": 1 },
                    "default_se_library": { "type": "string", "minLength": 1 }
                }
            },
            "asr": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "order": { "type": "array", "items": { "type": "string", "minLength": 1 } },
                    "when_unavailable": { "enum": ["fail", "next"], "default": "fail" },
                    "providers": {
                        "type": "object",
                        "additionalProperties": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["provider", "model"],
                            "properties": {
                                "provider": { "enum": ["openai", "gemini", "openai-compatible"] },
                                "model": { "type": "string", "minLength": 1 },
                                "api_key_file": { "type": "string", "minLength": 1 },
                                "base_url": { "type": "string", "minLength": 1 },
                                "thinking_level": { "enum": ["minimal", "low", "medium", "high"] }
                            }
                        }
                    }
                }
            }
        }
    })
}

pub fn editing_sections_schema() -> Value {
    let fade = FadeParams::default();
    let voice = VoiceParams::default();
    let qc = QcParams::default();
    json!({
        "analysis": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "long_wait_s": { "type": "number", "minimum": MIN_LONG_WAIT_SECONDS, "maximum": 600.0, "default": 5.0, "x-unit": "s", "x-stage": "analysis" },
                "asr_prompt": { "type": ["string", "null"], "minLength": 1, "default": null, "x-stage": "analysis" },
                "retake_markers": { "type": "array", "minItems": 1, "uniqueItems": true, "items": { "type": "string", "minLength": 1 }, "x-stage": "analysis" },
                "reading_aliases": {
                    "type": "object",
                    "additionalProperties": { "type": "object", "additionalProperties": { "type": "string", "minLength": 1 } },
                    "x-stage": "analysis"
                },
                "nonverbal": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "labels": { "type": "array", "items": { "type": "string", "minLength": 1 } },
                        "cues": { "type": "array", "items": { "type": "string", "minLength": 1 } },
                        "tokens": { "type": "array", "items": { "type": "string", "minLength": 1 } },
                        "patterns": { "type": "array", "items": { "type": "string", "minLength": 1 } }
                    },
                    "x-stage": "analysis"
                }
            }
        },
        "editing": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "pause": {
                    "type": ["object", "null"],
                    "additionalProperties": false,
                    "properties": {
                        "min_s": { "type": ["number", "null"], "minimum": 0.0, "maximum": MAX_PAUSE_SECONDS, "default": null, "x-unit": "s", "x-stage": "build" },
                        "max_s": { "type": ["number", "null"], "minimum": 0.0, "maximum": MAX_PAUSE_SECONDS, "default": null, "x-unit": "s", "x-stage": "build" }
                    }
                },
                "fade": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "cut_in_ms": { "type": "number", "minimum": MIN_FADE_MS, "maximum": MAX_FADE_MS, "default": fade.cut_in_ms, "x-unit": "ms", "x-stage": "build" },
                        "cut_out_ms": { "type": "number", "minimum": MIN_FADE_MS, "maximum": MAX_FADE_MS, "default": fade.cut_out_ms, "x-unit": "ms", "x-stage": "build" },
                        "quiet_crossfade_ms": { "type": "number", "minimum": MIN_FADE_MS, "maximum": MAX_FADE_MS, "default": fade.quiet_crossfade_ms, "x-unit": "ms", "x-stage": "build" },
                        "nondialogue_crossfade_ms": { "type": "number", "minimum": MIN_FADE_MS, "maximum": MAX_FADE_MS, "default": fade.nondialogue_crossfade_ms, "x-unit": "ms", "x-stage": "build" },
                        "sounding_crossfade_ms": { "type": "number", "minimum": MIN_FADE_MS, "maximum": MAX_FADE_MS, "default": fade.sounding_crossfade_ms, "x-unit": "ms", "x-stage": "build" }
                    }
                },
                "voice": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "target_lufs": { "type": ["number", "null"], "minimum": -60.0, "maximum": -6.0, "default": voice.target_lufs, "x-unit": "LUFS", "x-stage": "build" },
                        "overlay_gain_db": { "type": "number", "minimum": -144.0, "maximum": 0.0, "default": voice.overlay_gain_db, "x-unit": "dB", "x-stage": "build" }
                    }
                },
                "se": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "continuous_onset": { "enum": ["allow_unmasked", "require_voice_overlap"], "default": "allow_unmasked", "x-stage": "build" }
                    }
                }
            }
        },
        "qc": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "local_voice_diff_lu": { "type": "number", "minimum": -60.0, "maximum": 60.0, "default": qc.local_voice_diff_lu, "x-unit": "LU", "x-stage": "qc" },
                "cross_track_diff_lu": { "type": "number", "minimum": 0.0, "maximum": 60.0, "default": qc.cross_track_diff_lu, "x-unit": "LU", "x-stage": "qc" }
            }
        }
    })
}

pub fn profile_schema() -> Value {
    let sections = editing_sections_schema();
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "additionalProperties": false,
        "required": ["schema"],
        "properties": {
            "schema": { "const": PROFILE_SCHEMA_VERSION },
            "analysis": sections["analysis"],
            "editing": sections["editing"],
            "qc": sections["qc"]
        }
    })
}

pub const SE_LIBRARY_SCHEMA_VERSION: &str = "otohane.se-library.v1";
pub const SE_LABELS_SCHEMA_VERSION: &str = "otohane.se-labels.v1";

fn spatial_role_schema() -> Value {
    json!({
        "oneOf": [
            { "enum": ["center", "follow_actor"] },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["fixed"],
                "properties": {
                    "fixed": { "type": "number", "minimum": -1.0, "maximum": 1.0 }
                }
            }
        ]
    })
}

pub fn se_library_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "additionalProperties": false,
        "required": ["schema", "id", "assets"],
        "properties": {
            "schema": { "const": SE_LIBRARY_SCHEMA_VERSION },
            "id": { "type": "string", "minLength": 1 },
            "loudness_reference_lufs": { "type": ["number", "null"], "x-unit": "LUFS" },
            "categories": {
                "type": "object",
                "additionalProperties": { "type": "string", "minLength": 1 }
            },
            "assets": {
                "oneOf": [
                    { "type": "string", "minLength": 1 },
                    { "type": "array", "items": { "$ref": "#/$defs/asset" } }
                ]
            },
            "sounds": {
                "oneOf": [
                    { "type": "null" },
                    { "type": "string", "minLength": 1 },
                    { "type": "array", "items": { "$ref": "#/$defs/sound" } }
                ]
            }
        },
        "$defs": {
            "spatial_role": spatial_role_schema(),
            "asset": {
                "type": "object",
                "additionalProperties": false,
                "required": ["id", "path", "sha256"],
                "properties": {
                    "id": { "type": "string", "minLength": 1 },
                    "path": { "type": "string", "minLength": 1 },
                    "sha256": { "type": "string", "pattern": "^[0-9a-f]{64}$" },
                    "category": { "type": ["string", "null"], "minLength": 1 }
                }
            },
            "layer": {
                "type": "object",
                "additionalProperties": false,
                "required": ["asset", "range_s", "at_s"],
                "properties": {
                    "asset": { "type": "string", "minLength": 1 },
                    "range_s": {
                        "type": "array",
                        "minItems": 2,
                        "maxItems": 2,
                        "items": { "type": "number", "minimum": 0.0 }
                    },
                    "at_s": { "type": "number", "minimum": 0.0, "x-unit": "s" },
                    "gain_db": { "type": ["number", "null"], "x-unit": "dB" }
                }
            },
            "pattern": {
                "type": "object",
                "additionalProperties": false,
                "required": ["layers"],
                "properties": {
                    "layers": {
                        "type": "array",
                        "minItems": 1,
                        "items": { "$ref": "#/$defs/layer" }
                    }
                }
            },
            "sound": {
                "type": "object",
                "additionalProperties": false,
                "required": ["id", "names", "mode"],
                "properties": {
                    "id": { "type": "string", "minLength": 1 },
                    "names": {
                        "type": "array",
                        "minItems": 1,
                        "uniqueItems": true,
                        "items": { "type": "string", "minLength": 1 }
                    },
                    "mode": { "enum": ["one_shot", "continuous"] },
                    "asset": { "type": ["string", "null"], "minLength": 1 },
                    "range_s": {
                        "oneOf": [
                            { "type": "null" },
                            {
                                "type": "array",
                                "minItems": 2,
                                "maxItems": 2,
                                "items": { "type": "number", "minimum": 0.0 }
                            }
                        ]
                    },
                    "patterns": {
                        "oneOf": [
                            { "type": "null" },
                            {
                                "type": "array",
                                "minItems": 1,
                                "items": { "$ref": "#/$defs/pattern" }
                            }
                        ]
                    },
                    "gain_db": { "type": ["number", "null"], "x-unit": "dB" },
                    "gain_reference_lufs": { "type": ["number", "null"], "x-unit": "LUFS" },
                    "spatial_role": { "$ref": "#/$defs/spatial_role" },
                    "after_voice_gap_s": { "type": ["number", "null"], "minimum": 0.0, "x-unit": "s" },
                    "after_se_gap_s": { "type": ["number", "null"], "minimum": 0.0, "x-unit": "s" },
                    "end_post_roll_s": { "type": ["number", "null"], "minimum": 0.0, "x-unit": "s" },
                    "default_length_s": { "type": ["number", "null"], "exclusiveMinimum": 0.0, "x-unit": "s" },
                    "repeat_gap_s": { "type": ["number", "null"], "minimum": 0.0, "x-unit": "s" },
                    "allow_nonverbal_overlap": { "type": "boolean", "default": false },
                    "target": { "type": ["string", "null"], "minLength": 1 },
                    "site": { "type": ["string", "null"], "minLength": 1 },
                    "object": { "type": ["string", "null"], "minLength": 1 },
                    "review_state": { "enum": ["unheard", "heard", "rejected"], "default": "unheard" }
                }
            }
        }
    })
}

pub fn se_labels_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "additionalProperties": false,
        "required": ["schema", "labels"],
        "properties": {
            "schema": { "const": SE_LABELS_SCHEMA_VERSION },
            "labels": {
                "type": "object",
                "additionalProperties": { "$ref": "#/$defs/binding" }
            }
        },
        "$defs": {
            "spatial_role": spatial_role_schema(),
            "layer": {
                "type": "object",
                "additionalProperties": false,
                "required": ["at_s"],
                "properties": {
                    "asset": { "type": ["string", "null"], "minLength": 1 },
                    "path": { "type": ["string", "null"], "minLength": 1 },
                    "range_s": {
                        "oneOf": [
                            { "type": "null" },
                            {
                                "type": "array",
                                "minItems": 2,
                                "maxItems": 2,
                                "items": { "type": "number", "minimum": 0.0 }
                            }
                        ]
                    },
                    "source_start_s": { "type": ["number", "null"], "minimum": 0.0, "x-unit": "s" },
                    "source_end_s": { "type": ["number", "null"], "minimum": 0.0, "x-unit": "s" },
                    "at_s": { "type": "number", "minimum": 0.0, "x-unit": "s" },
                    "gain_db": { "type": ["number", "null"], "x-unit": "dB" }
                }
            },
            "pattern": {
                "type": "object",
                "additionalProperties": false,
                "required": ["layers"],
                "properties": {
                    "layers": {
                        "type": "array",
                        "minItems": 1,
                        "items": { "$ref": "#/$defs/layer" }
                    }
                }
            },
            "binding": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": { "type": ["string", "null"], "minLength": 1 },
                    "asset": { "type": ["string", "null"], "minLength": 1 },
                    "range_s": {
                        "oneOf": [
                            { "type": "null" },
                            {
                                "type": "array",
                                "minItems": 2,
                                "maxItems": 2,
                                "items": { "type": "number", "minimum": 0.0 }
                            }
                        ]
                    },
                    "source_start_s": { "type": ["number", "null"], "minimum": 0.0, "x-unit": "s" },
                    "source_end_s": { "type": ["number", "null"], "minimum": 0.0, "x-unit": "s" },
                    "patterns": {
                        "oneOf": [
                            { "type": "null" },
                            {
                                "type": "array",
                                "minItems": 1,
                                "items": { "$ref": "#/$defs/pattern" }
                            }
                        ]
                    },
                    "gain_db": { "type": ["number", "null"], "x-unit": "dB" },
                    "gain_reference_lufs": { "type": ["number", "null"], "x-unit": "LUFS" },
                    "spatial_role": { "$ref": "#/$defs/spatial_role" },
                    "after_voice_gap_s": { "type": ["number", "null"], "minimum": 0.0, "x-unit": "s" },
                    "after_se_gap_s": { "type": ["number", "null"], "minimum": 0.0, "x-unit": "s" },
                    "end_post_roll_s": { "type": ["number", "null"], "minimum": 0.0, "x-unit": "s" },
                    "default_length_s": { "type": ["number", "null"], "exclusiveMinimum": 0.0, "x-unit": "s" },
                    "repeat_gap_s": { "type": ["number", "null"], "minimum": 0.0, "x-unit": "s" },
                    "allow_nonverbal_overlap": { "type": "boolean", "default": false },
                    "target": { "type": ["string", "null"], "minLength": 1 },
                    "site": { "type": ["string", "null"], "minLength": 1 },
                    "object": { "type": ["string", "null"], "minLength": 1 }
                }
            }
        }
    })
}

fn work_audio_def_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "recording_session": { "type": ["string", "null"], "minLength": 1 },
            "reference_lufs": { "type": ["number", "null"], "x-unit": "LUFS" },
            "edit": { "type": ["string", "null"], "minLength": 1 },
            "delivery": { "type": ["string", "null"], "minLength": 1 },
            "processed": { "type": ["string", "null"], "minLength": 1 },
            "marker": { "type": ["string", "null"], "minLength": 1 }
        }
    })
}

fn work_recording_schema() -> Value {
    json!({
        "type": ["object", "null"],
        "additionalProperties": false,
        "properties": {
            "mute": {
                "oneOf": [
                    { "type": "null" },
                    {
                        "type": "array",
                        "uniqueItems": true,
                        "items": { "enum": ["edit", "delivery"] }
                    }
                ]
            },
            "marker_detection": {
                "oneOf": [
                    { "type": "null" },
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["threshold", "min_gap_frames"],
                        "properties": {
                            "threshold": { "type": "number", "exclusiveMinimum": 0.0 },
                            "min_gap_frames": { "type": "integer", "minimum": 0 }
                        }
                    }
                ]
            }
        }
    })
}

fn work_tracks_schema() -> Value {
    json!({
        "type": "array",
        "minItems": 1,
        "items": {
            "oneOf": [
                { "type": "string", "minLength": 1 },
                {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string", "minLength": 1 },
                        "script": { "type": ["string", "null"], "minLength": 1 },
                        "audio": {
                            "oneOf": [
                                { "type": "null" },
                                { "$ref": "#/$defs/audio" }
                            ]
                        },
                        "voices": {
                            "oneOf": [
                                { "type": "null" },
                                {
                                    "type": "object",
                                    "minProperties": 1,
                                    "additionalProperties": { "$ref": "#/$defs/audio" }
                                }
                            ]
                        },
                        "voices_template": {
                            "oneOf": [
                                { "type": "null" },
                                { "$ref": "#/$defs/audio" }
                            ]
                        },
                        "overlay_gain_db": { "type": ["number", "null"], "minimum": -144.0, "maximum": 0.0, "x-unit": "dB" }
                    }
                }
            ]
        }
    })
}

fn work_references_schema() -> Value {
    json!({
        "type": "array",
        "items": {
            "type": "object",
            "additionalProperties": false,
            "required": ["id", "audio"],
            "properties": {
                "id": { "type": "string", "minLength": 1 },
                "audio": { "type": "string", "minLength": 1 },
                "note": { "type": ["string", "null"] },
                "kind": { "enum": ["alternate_take", "other_scene", null] },
                "track": { "type": ["string", "null"], "minLength": 1 }
            }
        }
    })
}

pub fn work_schema() -> Value {
    let sections = editing_sections_schema();
    let presets: Vec<&str> = Preset::ALL.iter().map(|p| p.as_str()).collect();
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "additionalProperties": false,
        "required": ["schema", "work_id", "tracks"],
        "properties": {
            "schema": { "const": WORK_SCHEMA_VERSION },
            "work_id": { "type": "string", "minLength": 1 },
            "output": { "type": "string", "minLength": 1, "default": "build" },
            "preset": { "enum": presets, "default": "default" },
            "extends": { "type": ["string", "null"], "minLength": 1 },
            "cast": {
                "type": "object",
                "additionalProperties": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["name"],
                    "properties": {
                        "name": { "type": "string", "minLength": 1 },
                        "acting": { "type": ["string", "null"], "minLength": 1 }
                    }
                }
            },
            "script": { "type": ["string", "null"], "minLength": 1 },
            "audio": {
                "oneOf": [
                    { "type": "null" },
                    { "$ref": "#/$defs/audio" }
                ]
            },
            "se": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "libraries": { "type": "array", "items": { "type": "string", "minLength": 1 } },
                    "labels": { "type": ["string", "null"], "minLength": 1 }
                }
            },
            "recording": work_recording_schema(),
            "analysis": sections["analysis"],
            "editing": sections["editing"],
            "qc": sections["qc"],
            "tracks": work_tracks_schema(),
            "references": work_references_schema()
        },
        "$defs": {
            "audio": work_audio_def_schema()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemas_expose_expected_versions_and_strict_objects() {
        let machine = machine_schema();
        assert_eq!(
            machine["properties"]["schema"]["const"],
            MACHINE_SCHEMA_VERSION
        );
        assert_eq!(machine["additionalProperties"], false);

        let profile = profile_schema();
        assert_eq!(
            profile["properties"]["schema"]["const"],
            PROFILE_SCHEMA_VERSION
        );
        assert_eq!(profile["additionalProperties"], false);

        let work = work_schema();
        assert_eq!(work["properties"]["schema"]["const"], WORK_SCHEMA_VERSION);
        assert_eq!(
            work["properties"]["preset"]["enum"],
            json!(["default", "narration", "dialogue", "asmr"])
        );

        let se_lib = se_library_schema();
        assert_eq!(
            se_lib["properties"]["schema"]["const"],
            SE_LIBRARY_SCHEMA_VERSION
        );
        assert_eq!(se_lib["additionalProperties"], false);
        assert_eq!(
            se_lib["$defs"]["sound"]["properties"]["review_state"]["enum"],
            json!(["unheard", "heard", "rejected"])
        );

        let se_labels = se_labels_schema();
        assert_eq!(
            se_labels["properties"]["schema"]["const"],
            SE_LABELS_SCHEMA_VERSION
        );
        assert_eq!(se_labels["additionalProperties"], false);
        assert!(se_labels["$defs"]["binding"]["properties"]["path"].is_object());
        assert!(se_labels["$defs"]["binding"]["properties"]["gain_reference_lufs"].is_object());
        assert!(se_labels["$defs"]["binding"]["properties"]
            .get("sound")
            .is_none());

        assert_eq!(
            machine["properties"]["asr"]["properties"]["providers"]["additionalProperties"]
                ["properties"]["thinking_level"]["enum"],
            json!(["minimal", "low", "medium", "high"])
        );

        assert!(work["properties"]["audio"].is_object());
        assert!(work["properties"]["recording"].is_object());
        assert!(work["properties"]["references"].is_object());
        assert_eq!(work["properties"]["output"]["minLength"], 1);
        assert_eq!(work["properties"]["extends"]["minLength"], 1);
        assert_eq!(work["properties"]["script"]["minLength"], 1);
        assert_eq!(
            work["properties"]["se"]["properties"]["labels"]["minLength"],
            1
        );
        assert_eq!(
            work["properties"]["cast"]["additionalProperties"]["properties"]["acting"]["type"],
            json!(["string", "null"])
        );
        assert_eq!(
            work["properties"]["cast"]["additionalProperties"]["properties"]["acting"]["minLength"],
            1
        );
        assert_eq!(
            work["properties"]["tracks"]["items"]["oneOf"][1]["additionalProperties"],
            false
        );
        assert_eq!(
            work["properties"]["editing"]["properties"]["pause"]["properties"]["min_s"]["maximum"],
            MAX_PAUSE_SECONDS
        );
        assert_eq!(
            work["properties"]["editing"]["properties"]["pause"]["properties"]["max_s"]["maximum"],
            MAX_PAUSE_SECONDS
        );
        for key in [
            "cut_in_ms",
            "cut_out_ms",
            "quiet_crossfade_ms",
            "nondialogue_crossfade_ms",
            "sounding_crossfade_ms",
        ] {
            assert_eq!(
                work["properties"]["editing"]["properties"]["fade"]["properties"][key]["minimum"],
                MIN_FADE_MS
            );
        }
    }
}
