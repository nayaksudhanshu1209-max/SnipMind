use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub hotkey: String,
    pub active_provider: String,
    pub default_prompt: String,
    pub system_prompt: String,
    pub providers: Vec<ProviderConfig>,
    #[serde(default)]
    pub ocr: OcrConfig,
    #[serde(default)]
    pub ui: UiConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default = "default_temperature")]
    pub temperature: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrConfig {
    pub models_dir: String,
    pub ort_dll: String,
    pub mfd_model: String,
    pub text_det_model: String,
    pub text_rec_model: String,
    pub text_dict: String,
    pub mfr_encoder: String,
    pub mfr_decoder: String,
    pub mfr_tokenizer: String,
    pub threads: usize,
    pub max_tokens: usize,
    pub auto_invert_dark: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiConfig {
    pub width: i32,
    pub height: i32,
    pub always_on_top: bool,
    pub font_size: f32,
}

fn default_max_tokens() -> u32 {
    2048
}

fn default_temperature() -> f32 {
    0.2
}

impl Default for OcrConfig {
    fn default() -> Self {
        Self {
            models_dir: "models".to_string(),
            ort_dll: "onnxruntime.dll".to_string(),
            mfd_model: "mfd.onnx".to_string(),
            text_det_model: "ppocr_det.onnx".to_string(),
            text_rec_model: "ppocr_rec.onnx".to_string(),
            text_dict: "ppocr_keys_en.txt".to_string(),
            mfr_encoder: "mfr/encoder_model.onnx".to_string(),
            mfr_decoder: "mfr/decoder_model_merged.onnx".to_string(),
            mfr_tokenizer: "mfr/tokenizer.json".to_string(),
            threads: 0,
            max_tokens: 384,
            auto_invert_dark: true,
        }
    }
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            width: 620,
            height: 680,
            always_on_top: true,
            font_size: 14.0,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey: "Ctrl+Alt+S".to_string(),
            active_provider: "OpenAI".to_string(),
            default_prompt: "Solve or explain clearly step-by-step.".to_string(),
            system_prompt: "You are a precise, concise tutor and technical assistant. Use clean Markdown. Write inline math with $...$ and display equations with $$...$$.".to_string(),
            providers: vec![
                ProviderConfig {
                    name: "OpenAI".to_string(),
                    base_url: "https://api.openai.com/v1".to_string(),
                    api_key: "YOUR_OPENAI_API_KEY".to_string(),
                    model: "gpt-4o-mini".to_string(),
                    max_tokens: 2048,
                    temperature: 0.2,
                },
                ProviderConfig {
                    name: "Groq".to_string(),
                    base_url: "https://api.groq.com/openai/v1".to_string(),
                    api_key: "YOUR_GROQ_API_KEY".to_string(),
                    model: "llama-3.3-70b-versatile".to_string(),
                    max_tokens: 2048,
                    temperature: 0.2,
                },
                ProviderConfig {
                    name: "Gemini (OpenAI Compat)".to_string(),
                    base_url: "https://generativelanguage.googleapis.com/v1beta/openai".to_string(),
                    api_key: "YOUR_GEMINI_API_KEY".to_string(),
                    model: "gemini-2.5-flash".to_string(),
                    max_tokens: 2048,
                    temperature: 0.2,
                },
            ],
            ocr: OcrConfig::default(),
            ui: UiConfig::default(),
        }
    }
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn config_path() -> PathBuf {
    exe_dir().join("config.toml")
}

pub fn load_or_create() -> Config {
    let path = config_path();
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(cfg) = toml::from_str::<Config>(&raw) {
            return cfg;
        }
    }
    let cfg = Config::default();
    let _ = save(&cfg);
    cfg
}

pub fn save(cfg: &Config) -> Result<(), String> {
    let path = config_path();
    let text = toml::to_string_pretty(cfg).map_err(|e| format!("TOML encode error: {e}"))?;
    fs::write(path, text).map_err(|e| format!("Failed writing config.toml: {e}"))
}

pub fn active_provider(cfg: &Config) -> Option<&ProviderConfig> {
    cfg.providers
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(&cfg.active_provider))
        .or_else(|| cfg.providers.first())
}

/// Parses hotkey strings like "Ctrl+Alt+S", "Win+Shift+A", "Alt+Q", "Ctrl+Shift+F2".
pub fn parse_hotkey(spec: &str) -> (u32, u32) {
    let mut mods: u32 = MOD_NOREPEAT.0;
    let mut vk: u32 = 0x53; // Default 'S'

    for part in spec.split('+').map(|s| s.trim().to_ascii_uppercase()) {
        match part.as_str() {
            "CTRL" | "CONTROL" => mods |= MOD_CONTROL.0,
            "ALT" => mods |= MOD_ALT.0,
            "SHIFT" => mods |= MOD_SHIFT.0,
            "WIN" | "SUPER" => mods |= MOD_WIN.0,
            "SPACE" => vk = 0x20,
            "TAB" => vk = 0x09,
            "INSERT" | "INS" => vk = 0x2D,
            "PRINTSCREEN" | "PRTSC" => vk = 0x2C,
            s if s.starts_with('F') && s.len() <= 3 => {
                if let Ok(n) = s[1..].parse::<u32>() {
                    if (1..=12).contains(&n) {
                        vk = 0x70 + (n - 1);
                    }
                }
            }
            s if s.len() == 1 => {
                let b = s.as_bytes()[0];
                if b.is_ascii_alphanumeric() {
                    vk = b as u32;
                }
            }
            _ => {}
        }
    }

    (mods, vk)
}
