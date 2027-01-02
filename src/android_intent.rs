use android_activity::AndroidApp;
use jni::{
    JavaVM, jni_sig, jni_str,
    objects::{JByteArray, JObject, JString, JValue},
};

pub enum IncomingIntent {
    OpenRouterCode(String),
    File { name: String, bytes: Vec<u8> },
    SharedText(String),
}

pub fn open_url_in_browser(app: &AndroidApp, url: &str) -> Result<(), String> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr();
    vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr.cast()) };
        let action_view = env.new_string("android.intent.action.VIEW")?;
        let url_str = env.new_string(url)?;
        let uri = env
            .call_static_method(
                jni_str!("android/net/Uri"),
                jni_str!("parse"),
                jni_sig!("(Ljava/lang/String;)Landroid/net/Uri;"),
                &[JValue::Object(&url_str)],
            )?
            .l()?;
        let intent = env.new_object(
            jni_str!("android/content/Intent"),
            jni_sig!("(Ljava/lang/String;Landroid/net/Uri;)V"),
            &[JValue::Object(&action_view), JValue::Object(&uri)],
        )?;
        // Open as an Android Custom Tab sheet when supported (Chrome/Fennec/Brave) so closing
        // drops the user straight back into ullama without leaving stray browser tabs behind.
        let extras = env.new_object(jni_str!("android/os/Bundle"), jni_sig!("()V"), &[])?;
        let session_key = env.new_string("android.support.customtabs.extra.SESSION")?;
        let null_binder = JObject::null();
        let _ = env.call_method(
            &extras,
            jni_str!("putBinder"),
            jni_sig!("(Ljava/lang/String;Landroid/os/IBinder;)V"),
            &[JValue::Object(&session_key), JValue::Object(&null_binder)],
        )?;
        let _ = env.call_method(
            &intent,
            jni_str!("putExtras"),
            jni_sig!("(Landroid/os/Bundle;)Landroid/content/Intent;"),
            &[JValue::Object(&extras)],
        )?;
        let toolbar_key = env.new_string("android.support.customtabs.extra.TOOLBAR_COLOR")?;
        let toolbar_color: i32 = 0xFF161B22u32 as i32; // #161b22 dark slate matching ullama
        let _ = env.call_method(
            &intent,
            jni_str!("putExtra"),
            jni_sig!("(Ljava/lang/String;I)Landroid/content/Intent;"),
            &[JValue::Object(&toolbar_key), JValue::Int(toolbar_color)],
        )?;
        let title_key = env.new_string("android.support.customtabs.extra.TITLE_VISIBILITY")?;
        let _ = env.call_method(
            &intent,
            jni_str!("putExtra"),
            jni_sig!("(Ljava/lang/String;I)Landroid/content/Intent;"),
            &[JValue::Object(&title_key), JValue::Int(0)],
        )?;
        let flag_no_history: i32 = 0x40000000; // Intent.FLAG_ACTIVITY_NO_HISTORY
        let _ = env.call_method(
            &intent,
            jni_str!("addFlags"),
            jni_sig!("(I)Landroid/content/Intent;"),
            &[JValue::Int(flag_no_history)],
        )?;
        let _ = env.call_method(
            &activity,
            jni_str!("startActivity"),
            jni_sig!("(Landroid/content/Intent;)V"),
            &[JValue::Object(&intent)],
        )?;
        // Prevent `activity` wrapper from deleting the borrowed NativeActivity global ref.
        let _ = activity.into_raw();
        Ok(())
    })
    .map_err(|err| format!("failed to open browser: {err}"))
}

pub fn consume_incoming_intent(app: &AndroidApp) -> Option<IncomingIntent> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr();
    vm.attach_current_thread(|env| -> jni::errors::Result<Option<IncomingIntent>> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr.cast()) };
        let result = read_intent(env, &activity);
        let _ = activity.into_raw();
        result
    })
    .ok()
    .flatten()
}

fn read_intent<'local>(
    env: &mut jni::Env<'local>,
    activity: &JObject<'local>,
) -> jni::errors::Result<Option<IncomingIntent>> {
    let intent = env
        .call_method(
            activity,
            jni_str!("getIntent"),
            jni_sig!("()Landroid/content/Intent;"),
            &[],
        )?
        .l()?;
    if intent.is_null() {
        return Ok(None);
    }

    let action_obj = env
        .call_method(
            &intent,
            jni_str!("getAction"),
            jni_sig!("()Ljava/lang/String;"),
            &[],
        )?
        .l()?;
    if action_obj.is_null() {
        return Ok(None);
    }
    let action = unsafe { JString::from_raw(env, action_obj.into_raw()) }.to_string();

    if action == "android.intent.action.SEND" {
        let extra_key = env.new_string("android.intent.extra.TEXT")?;
        let text_obj = env
            .call_method(
                &intent,
                jni_str!("getStringExtra"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
                &[JValue::Object(&extra_key)],
            )?
            .l()?;
        if !text_obj.is_null() {
            let text = unsafe { JString::from_raw(env, text_obj.into_raw()) }.to_string();
            clear_intent(env, activity)?;
            return Ok(Some(IncomingIntent::SharedText(text)));
        }
        return Ok(None);
    }

    if action == "android.intent.action.VIEW" {
        let uri = env
            .call_method(
                &intent,
                jni_str!("getData"),
                jni_sig!("()Landroid/net/Uri;"),
                &[],
            )?
            .l()?;
        if uri.is_null() {
            return Ok(None);
        }
        let uri_str_obj = env
            .call_method(
                &uri,
                jni_str!("toString"),
                jni_sig!("()Ljava/lang/String;"),
                &[],
            )?
            .l()?;
        let uri_str = unsafe { JString::from_raw(env, uri_str_obj.into_raw()) }.to_string();

        if uri_str.starts_with("ullama://auth/openrouter") {
            let param_key = env.new_string("code")?;
            let code_obj = env
                .call_method(
                    &uri,
                    jni_str!("getQueryParameter"),
                    jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
                    &[JValue::Object(&param_key)],
                )?
                .l()?;
            if !code_obj.is_null() {
                let code = unsafe { JString::from_raw(env, code_obj.into_raw()) }.to_string();
                clear_intent(env, activity)?;
                return Ok(Some(IncomingIntent::OpenRouterCode(code)));
            }
            return Ok(None);
        }

        let name = uri_str
            .rsplit('/')
            .next()
            .unwrap_or("imported.ulam")
            .split('?')
            .next()
            .unwrap_or("imported.ulam")
            .to_string();

        let resolver = env
            .call_method(
                activity,
                jni_str!("getContentResolver"),
                jni_sig!("()Landroid/content/ContentResolver;"),
                &[],
            )?
            .l()?;
        let stream = env
            .call_method(
                &resolver,
                jni_str!("openInputStream"),
                jni_sig!("(Landroid/net/Uri;)Ljava/io/InputStream;"),
                &[JValue::Object(&uri)],
            )?
            .l()?;
        if stream.is_null() {
            return Ok(None);
        }

        let mut bytes = Vec::new();
        let buf = env.new_byte_array(16 * 1024)?;
        loop {
            let n = env
                .call_method(
                    &stream,
                    jni_str!("read"),
                    jni_sig!("([B)I"),
                    &[JValue::Object(&buf)],
                )?
                .i()?;
            if n <= 0 {
                break;
            }
            let mut chunk = vec![0i8; n as usize];
            let arr = unsafe { JByteArray::from_raw(env, buf.as_raw()) };
            arr.get_region(env, 0, &mut chunk)?;
            let _ = arr.into_raw();
            bytes.extend(chunk.into_iter().map(|b| b as u8));
        }
        let _ = env.call_method(&stream, jni_str!("close"), jni_sig!("()V"), &[]);
        clear_intent(env, activity)?;
        return Ok(Some(IncomingIntent::File { name, bytes }));
    }

    Ok(None)
}

fn clear_intent<'local>(
    env: &mut jni::Env<'local>,
    activity: &JObject<'local>,
) -> jni::errors::Result<()> {
    let empty = env.new_object(jni_str!("android/content/Intent"), jni_sig!("()V"), &[])?;
    let _ = env.call_method(
        activity,
        jni_str!("setIntent"),
        jni_sig!("(Landroid/content/Intent;)V"),
        &[JValue::Object(&empty)],
    )?;
    Ok(())
}

pub const SPEECH_REQUEST_CODE: i32 = 1001;

pub fn show_prompt_keyboard(app: &AndroidApp, initial_text: &str) {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr();
    let _ = vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr.cast()) };
        let jtext = env.new_string(initial_text)?;
        let _ = env.call_method(
            &activity,
            jni_str!("showPromptKeyboard"),
            jni_sig!("(Ljava/lang/String;)V"),
            &[JValue::Object(&jtext)],
        )?;
        let _ = activity.into_raw();
        Ok(())
    });
}

pub fn sync_prompt_keyboard_text(app: &AndroidApp, text: &str) {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr();
    let _ = vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr.cast()) };
        let jtext = env.new_string(text)?;
        let _ = env.call_method(
            &activity,
            jni_str!("syncPromptKeyboardText"),
            jni_sig!("(Ljava/lang/String;)V"),
            &[JValue::Object(&jtext)],
        )?;
        let _ = activity.into_raw();
        Ok(())
    });
}

pub fn hide_prompt_keyboard(app: &AndroidApp) {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr();
    let _ = vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr.cast()) };
        let _ = env.call_method(&activity, jni_str!("hidePromptKeyboard"), jni_sig!("()V"), &[]);
        let _ = activity.into_raw();
        Ok(())
    });
}

pub fn set_drawer_open(app: &AndroidApp, open: bool) {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr();
    let _ = vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr.cast()) };
        let _ = env.call_method(
            &activity,
            jni_str!("setDrawerOpen"),
            jni_sig!("(Z)V"),
            &[JValue::Bool(open)],
        );
        let _ = activity.into_raw();
        Ok(())
    });
}

pub fn start_speech_recognition(
    app: &AndroidApp,
    prompt: &str,
    language: &str,
) -> Result<(), String> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr();
    vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr.cast()) };
        let jprompt = env.new_string(prompt)?;
        let jlanguage = env.new_string(language)?;
        let _ = env.call_method(
            &activity,
            jni_str!("launchSpeechRecognition"),
            jni_sig!("(Ljava/lang/String;Ljava/lang/String;)V"),
            &[JValue::Object(&jprompt), JValue::Object(&jlanguage)],
        )?;
        let _ = activity.into_raw();
        Ok(())
    })
    .map_err(|err| format!("failed to start speech recognition: {err}"))
}

pub fn start_camera_capture(app: &AndroidApp) -> Result<(), String> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr();
    vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr.cast()) };
        let _ = env.call_method(&activity, jni_str!("launchCameraCapture"), jni_sig!("()V"), &[]);
        let _ = activity.into_raw();
        Ok(())
    })
    .map_err(|err| format!("failed to start camera capture: {err}"))
}

pub fn read_clipboard_text(app: &AndroidApp) -> Option<String> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr();
    vm.attach_current_thread(|env| -> jni::errors::Result<Option<String>> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr.cast()) };
        let obj = env
            .call_method(
                &activity,
                jni_str!("readClipboardText"),
                jni_sig!("()Ljava/lang/String;"),
                &[],
            )?
            .l()?;
        let _ = activity.into_raw();
        if obj.is_null() {
            return Ok(None);
        }
        let text = unsafe { JString::from_raw(env, obj.into_raw()) }.to_string();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(trimmed.to_string()))
        }
    })
    .ok()
    .flatten()
}
