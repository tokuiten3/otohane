use super::{
    machine::MACHINE_SCHEMA_VERSION,
    params::{
        FadeParams, Preset, QcParams, VoiceParams, MIN_LONG_WAIT_SECONDS, PROFILE_SCHEMA_VERSION,
        WORK_SCHEMA_VERSION,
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
                                "thinking_level": { "type": "string", "minLength": 1 }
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
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "min_s": { "type": ["number", "null"], "minimum": 0.0, "default": null, "x-unit": "s", "x-stage": "build" },
                        "max_s": { "type": ["number", "null"], "minimum": 0.0, "default": null, "x-unit": "s", "x-stage": "build" }
                    }
                },
                "fade": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "cut_in_ms": { "type": "number", "minimum": 0.0, "maximum": 5000.0, "default": fade.cut_in_ms, "x-unit": "ms", "x-stage": "build" },
                        "cut_out_ms": { "type": "number", "minimum": 0.0, "maximum": 5000.0, "default": fade.cut_out_ms, "x-unit": "ms", "x-stage": "build" },
                        "quiet_crossfade_ms": { "type": "number", "minimum": 0.0, "maximum": 5000.0, "default": fade.quiet_crossfade_ms, "x-unit": "ms", "x-stage": "build" },
                        "nondialogue_crossfade_ms": { "type": "number", "minimum": 0.0, "maximum": 5000.0, "default": fade.nondialogue_crossfade_ms, "x-unit": "ms", "x-stage": "build" },
                        "sounding_crossfade_ms": { "type": "number", "minimum": 0.0, "maximum": 5000.0, "default": fade.sounding_crossfade_ms, "x-unit": "ms", "x-stage": "build" }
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
            "output": { "type": "string", "default": "build" },
            "preset": { "enum": presets, "default": "default" },
            "extends": { "type": ["string", "null"] },
            "cast": {
                "type": "object",
                "additionalProperties": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["name"],
                    "properties": {
                        "name": { "type": "string", "minLength": 1 },
                        "acting": { "type": "string" }
                    }
                }
            },
            "script": { "type": ["string", "null"] },
            "se": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "libraries": { "type": "array", "items": { "type": "string", "minLength": 1 } },
                    "labels": { "type": ["string", "null"] }
                }
            },
            "analysis": sections["analysis"],
            "editing": sections["editing"],
            "qc": sections["qc"],
            "tracks": { "type": "array", "minItems": 1 }
        }
    })
}
