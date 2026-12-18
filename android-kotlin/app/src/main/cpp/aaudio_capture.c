// Thin JNI wrapper around AAudio input streams.
//
// Why native: on this class of devices (MediaTek, HyperOS) the normal
// AudioRecord capture path is batched into ~200 ms chunks while the screen
// is off. AAudio's low-latency mode can open the MMAP / fast capture path,
// which reads straight from the DSP ring buffer and is not batched.

#include <jni.h>
#include <aaudio/AAudio.h>
#include <android/log.h>
#include <stdint.h>
#include <stdlib.h>

#define TAG "MicDroidNative"
#define LOGI(...) __android_log_print(ANDROID_LOG_INFO, TAG, __VA_ARGS__)
#define LOGW(...) __android_log_print(ANDROID_LOG_WARN, TAG, __VA_ARGS__)

static AAudioStream *open_stream(int32_t preset, int32_t rate, aaudio_sharing_mode_t sharing,
                                 aaudio_result_t *err) {
    AAudioStreamBuilder *b = NULL;
    *err = AAudio_createStreamBuilder(&b);
    if (*err != AAUDIO_OK) return NULL;
    AAudioStreamBuilder_setDirection(b, AAUDIO_DIRECTION_INPUT);
    AAudioStreamBuilder_setFormat(b, AAUDIO_FORMAT_PCM_I16);
    AAudioStreamBuilder_setChannelCount(b, 1);
    AAudioStreamBuilder_setSampleRate(b, rate);
    AAudioStreamBuilder_setPerformanceMode(b, AAUDIO_PERFORMANCE_MODE_LOW_LATENCY);
    AAudioStreamBuilder_setSharingMode(b, sharing);
    AAudioStreamBuilder_setInputPreset(b, preset);
    AAudioStream *s = NULL;
    *err = AAudioStreamBuilder_openStream(b, &s);
    AAudioStreamBuilder_delete(b);
    if (*err != AAUDIO_OK) return NULL;
    return s;
}

// Returns a stream handle (0 on failure). `info` (int[6]) receives:
// sample rate, channel count, sharing mode, performance mode, frames per
// burst, buffer capacity; or the AAudio error code in info[0] on failure.
JNIEXPORT jlong JNICALL
Java_com_local_micdroid_AAudioCapture_nativeOpen(JNIEnv *env, jclass cls, jint preset, jint rate,
                                               jintArray info) {
    (void) cls;
    aaudio_result_t err;
    AAudioStream *s = open_stream(preset, rate, AAUDIO_SHARING_MODE_EXCLUSIVE, &err);
    if (s == NULL) {
        LOGW("exclusive open failed (%s), trying shared", AAudio_convertResultToText(err));
        s = open_stream(preset, rate, AAUDIO_SHARING_MODE_SHARED, &err);
    }
    jint out[6] = {0};
    if (s == NULL) {
        out[0] = err;
        (*env)->SetIntArrayRegion(env, info, 0, 6, out);
        return 0;
    }
    if (AAudioStream_getSampleRate(s) != rate || AAudioStream_getChannelCount(s) != 1 ||
        AAudioStream_getFormat(s) != AAUDIO_FORMAT_PCM_I16) {
        LOGW("stream format mismatch: %d Hz, %d ch, fmt %d", AAudioStream_getSampleRate(s),
             AAudioStream_getChannelCount(s), AAudioStream_getFormat(s));
        AAudioStream_close(s);
        out[0] = AAUDIO_ERROR_INVALID_FORMAT;
        (*env)->SetIntArrayRegion(env, info, 0, 6, out);
        return 0;
    }
    err = AAudioStream_requestStart(s);
    if (err != AAUDIO_OK) {
        AAudioStream_close(s);
        out[0] = err;
        (*env)->SetIntArrayRegion(env, info, 0, 6, out);
        return 0;
    }
    out[0] = AAudioStream_getSampleRate(s);
    out[1] = AAudioStream_getChannelCount(s);
    out[2] = AAudioStream_getSharingMode(s);
    out[3] = AAudioStream_getPerformanceMode(s);
    out[4] = AAudioStream_getFramesPerBurst(s);
    out[5] = AAudioStream_getBufferCapacityInFrames(s);
    (*env)->SetIntArrayRegion(env, info, 0, 6, out);
    LOGI("opened: %d Hz sharing=%d perf=%d burst=%d cap=%d", out[0], out[2], out[3], out[4],
         out[5]);
    return (jlong) (intptr_t) s;
}

// Blocking read of up to `frames` frames (timeout 500 ms). Returns frames
// read, or a negative AAudio error.
JNIEXPORT jint JNICALL
Java_com_local_micdroid_AAudioCapture_nativeRead(JNIEnv *env, jclass cls, jlong handle,
                                               jshortArray buf, jint frames) {
    (void) cls;
    AAudioStream *s = (AAudioStream *) (intptr_t) handle;
    jshort *p = (*env)->GetPrimitiveArrayCritical(env, buf, NULL);
    if (p == NULL) return AAUDIO_ERROR_NO_MEMORY;
    aaudio_result_t n = AAudioStream_read(s, p, frames, 500LL * 1000 * 1000);
    (*env)->ReleasePrimitiveArrayCritical(env, buf, p, 0);
    return n;
}

// Non-blocking read: returns whatever is available right now (>= 0) or a
// negative AAudio error.
JNIEXPORT jint JNICALL
Java_com_local_micdroid_AAudioCapture_nativeReadNow(JNIEnv *env, jclass cls, jlong handle,
                                                  jshortArray buf, jint frames) {
    (void) cls;
    AAudioStream *s = (AAudioStream *) (intptr_t) handle;
    jshort *p = (*env)->GetPrimitiveArrayCritical(env, buf, NULL);
    if (p == NULL) return AAUDIO_ERROR_NO_MEMORY;
    aaudio_result_t n = AAudioStream_read(s, p, frames, 0);
    (*env)->ReleasePrimitiveArrayCritical(env, buf, p, 0);
    return n;
}

// Frames captured by the device so far (for overrun diagnostics); -1 if unknown.
JNIEXPORT jlong JNICALL
Java_com_local_micdroid_AAudioCapture_nativeFramesWritten(JNIEnv *env, jclass cls, jlong handle) {
    (void) env;
    (void) cls;
    return AAudioStream_getFramesWritten((AAudioStream *) (intptr_t) handle);
}

JNIEXPORT jint JNICALL
Java_com_local_micdroid_AAudioCapture_nativeXRuns(JNIEnv *env, jclass cls, jlong handle) {
    (void) env;
    (void) cls;
    return AAudioStream_getXRunCount((AAudioStream *) (intptr_t) handle);
}

JNIEXPORT void JNICALL
Java_com_local_micdroid_AAudioCapture_nativeClose(JNIEnv *env, jclass cls, jlong handle) {
    (void) env;
    (void) cls;
    AAudioStream *s = (AAudioStream *) (intptr_t) handle;
    if (s == NULL) return;
    AAudioStream_requestStop(s);
    AAudioStream_close(s);
}
