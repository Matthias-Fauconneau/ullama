pub mod bundled_examples {
    include!(concat!(env!("OUT_DIR"), "/bundled_examples.rs"));
}
pub mod gemini;
pub mod harness;
pub mod openrouter;
pub mod relay_examples;

#[cfg(target_os = "android")]
mod android_app;
#[cfg(target_os = "android")]
mod android_intent;
#[cfg(target_os = "android")]
mod code_overlay;

#[cfg(target_os = "android")]
pub use android_app::*;