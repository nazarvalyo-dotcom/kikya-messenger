//! Android runtime microphone permission (JNI) and no-op stubs for other platforms.

#[cfg(target_os = "android")]
mod imp {
    use jni::{
        errors::Result as JniResult,
        objects::{JObject, JValue},
        strings::JNIString,
        sys::jobject,
        Env, JavaVM,
    };
    use ndk_context::AndroidContext;

    const RECORD_AUDIO: &str = "android.permission.RECORD_AUDIO";
    const PERMISSION_GRANTED: i32 = 0;
    const REQUEST_CODE: i32 = 0x4b49;

    fn with_activity<F, R>(f: F) -> JniResult<R>
    where
        for<'j> F: FnOnce(&mut Env<'j>, JObject<'j>) -> JniResult<R>,
    {
        let context: AndroidContext = ndk_context::android_context();
        // SAFETY: ndk-context is initialised by android-activity before android_main runs.
        let vm = unsafe { JavaVM::from_raw(context.vm().cast()) };
        let raw = context.context() as jobject;
        vm.attach_current_thread(|env: &mut Env<'_>| {
            // SAFETY: the activity is a valid global reference for the process lifetime.
            let activity = unsafe { JObject::from_raw(env, raw) };
            f(env, activity)
        })
    }

    pub fn granted() -> bool {
        with_activity(|env, activity| {
            let permission = env.new_string(RECORD_AUDIO)?;
            let permission_ref: &JObject = permission.as_ref();
            let result = env
                .call_method(
                    &activity,
                    JNIString::new("checkSelfPermission"),
                    jni::jni_sig!("(Ljava/lang/String;)I"),
                    &[JValue::Object(permission_ref)],
                )?
                .i()?;
            Ok(result == PERMISSION_GRANTED)
        })
        .unwrap_or(false)
    }

    pub fn request() {
        let result = with_activity(|env, activity| {
            let permission = env.new_string(RECORD_AUDIO)?;
            let permission_ref: &JObject = permission.as_ref();
            let array = env.new_object_array(1, jni::jni_str!("java/lang/String"), permission_ref)?;
            let array_ref: &JObject = array.as_ref();
            env.call_method(
                &activity,
                JNIString::new("requestPermissions"),
                jni::jni_sig!("([Ljava/lang/String;I)V"),
                &[JValue::Object(array_ref), JValue::Int(REQUEST_CODE)],
            )?;
            Ok(())
        });
        if let Err(e) = result {
            eprintln!("microphone permission request failed: {e}");
        }
    }
}

#[cfg(target_os = "android")]
pub fn mic_permission_granted() -> bool {
    imp::granted()
}

#[cfg(target_os = "android")]
pub fn request_mic_permission() {
    imp::request()
}

#[cfg(not(target_os = "android"))]
pub fn mic_permission_granted() -> bool {
    true
}

#[cfg(not(target_os = "android"))]
pub fn request_mic_permission() {}
