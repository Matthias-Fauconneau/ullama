package io.github.matthias_fauconneau.ullama;

import android.app.NativeActivity;
import android.app.PendingIntent;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.res.Configuration;
import android.graphics.Bitmap;
import android.os.Build;
import android.os.Bundle;
import android.provider.MediaStore;
import android.speech.RecognizerIntent;
import android.text.Editable;
import android.text.InputType;
import android.text.TextWatcher;
import android.util.Log;
import android.view.KeyEvent;
import android.view.View;
import android.view.WindowInsets;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.TextView;
import java.io.ByteArrayOutputStream;
import java.util.ArrayDeque;
import java.util.ArrayList;

public class UllamaActivity extends NativeActivity
    implements TextWatcher,
        TextView.OnEditorActionListener,
        View.OnApplyWindowInsetsListener,
        View.OnLayoutChangeListener,
        Runnable {
    public static final int SPEECH_REQUEST_CODE = 1001;
    public static final int CAMERA_REQUEST_CODE = 1002;
    public static final String ACTION_SPEECH_RESULT =
        "io.github.matthias_fauconneau.ullama.SPEECH_RESULT";

    private EditText hiddenInput;
    private boolean updatingText = false;
    private String pendingSpeechLanguage = "";
    private int systemGestureLeftPx = 0;
    private int systemGestureRightPx = 0;
    private int lastExclusionWidth = 0;
    private int lastExclusionHeight = 0;
    private int lastExclusionLeft = 0;
    private int lastExclusionRight = 0;
    private boolean drawerOpen = true;
    private boolean lastExclusionDrawerOpen = true;
    private final ArrayDeque<Integer> pendingActions = new ArrayDeque<Integer>();
    private final ArrayDeque<String> pendingTexts = new ArrayDeque<String>();

    static {
        System.loadLibrary("ullama");
    }

    private static native void nativeOnPromptText(String text);
    private static native void nativeOnPromptSubmit(String text);
    private static native void nativeOnSpeechResult(String text);
    private static native void nativeOnSpeechCancel();
    private static native void nativeOnImageCaptured(byte[] jpegBytes);
    private static native void nativeOnImageCancel();
    private static native void nativeOnImeHeightChanged(int heightPx);
    private static native void nativeOnFontScaleChanged(float fontScale);
    private static native void nativeOnClipboardText(String text);
    private static native boolean nativeOnBackPressed();

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        hiddenInput = new EditText(this);
        hiddenInput.setInputType(
            InputType.TYPE_CLASS_TEXT
                | InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
                | InputType.TYPE_TEXT_FLAG_AUTO_CORRECT
        );
        hiddenInput.setImeOptions(EditorInfo.IME_ACTION_SEND | EditorInfo.IME_FLAG_NO_EXTRACT_UI);
        hiddenInput.setAlpha(0.0f);
        hiddenInput.setFocusable(true);
        hiddenInput.setFocusableInTouchMode(true);
        hiddenInput.setBackground(null);
        hiddenInput.addTextChangedListener(this);
        hiddenInput.setOnEditorActionListener(this);

        FrameLayout.LayoutParams params = new FrameLayout.LayoutParams(1, 1);
        addContentView(hiddenInput, params);
        if (getWindow() != null && getWindow().getDecorView() != null) {
            View decorView = getWindow().getDecorView();
            decorView.setOnApplyWindowInsetsListener(this);
            decorView.addOnLayoutChangeListener(this);
            updateSystemGestureExclusion(decorView);
        }
        if (getResources() != null && getResources().getConfiguration() != null) {
            nativeOnFontScaleChanged(getResources().getConfiguration().fontScale);
        }
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        if (newConfig != null) {
            nativeOnFontScaleChanged(newConfig.fontScale);
        }
    }

    @Override
    public WindowInsets onApplyWindowInsets(View view, WindowInsets insets) {
        if (Build.VERSION.SDK_INT >= 30) {
            int imeBottom = insets.getInsets(WindowInsets.Type.ime()).bottom;
            nativeOnImeHeightChanged(imeBottom);
            android.graphics.Insets gestureInsets =
                insets.getInsets(WindowInsets.Type.systemGestures());
            systemGestureLeftPx = gestureInsets.left;
            systemGestureRightPx = gestureInsets.right;
        } else if (Build.VERSION.SDK_INT >= 29) {
            android.graphics.Insets gestureInsets = insets.getSystemGestureInsets();
            systemGestureLeftPx = gestureInsets.left;
            systemGestureRightPx = gestureInsets.right;
        }
        updateSystemGestureExclusion(view);
        return view.onApplyWindowInsets(insets);
    }

    @Override
    public void onLayoutChange(
        View view,
        int left,
        int top,
        int right,
        int bottom,
        int oldLeft,
        int oldTop,
        int oldRight,
        int oldBottom
    ) {
        updateSystemGestureExclusion(view);
    }

    private void updateSystemGestureExclusion(View view) {
        if (Build.VERSION.SDK_INT < 29 || view == null) {
            return;
        }
        int width = view.getWidth();
        int height = view.getHeight();
        if (width <= 0 || height <= 0) {
            return;
        }
        float density = getResources().getDisplayMetrics().density;
        int minEdge = Math.max(Math.max(64, width / 12), (int) (48 * density));
        int extraPadding = (int) (16 * density);
        int maxEdge = width / 4;
        int leftEdge = Math.min(maxEdge, Math.max(minEdge, systemGestureLeftPx + extraPadding));
        int rightEdge = Math.min(maxEdge, Math.max(minEdge, systemGestureRightPx + extraPadding));
        if (width == lastExclusionWidth
            && height == lastExclusionHeight
            && leftEdge == lastExclusionLeft
            && rightEdge == lastExclusionRight
            && drawerOpen == lastExclusionDrawerOpen) {
            return;
        }
        lastExclusionWidth = width;
        lastExclusionHeight = height;
        lastExclusionLeft = leftEdge;
        lastExclusionRight = rightEdge;
        lastExclusionDrawerOpen = drawerOpen;

        // Only exclude the single edge where the drawer handle tab currently lives,
        // so Android's Back gesture always works on the opposite edge and above/below the tab.
        int tabHalf = Math.min(Math.max(100, height / 8), 210);
        int maxHalfBand = (int) (100 * density);
        int halfBand = Math.min(maxHalfBand, tabHalf + (int) (12 * density));
        int centerY = height / 2;
        java.util.List<android.graphics.Rect> rects = new java.util.ArrayList<android.graphics.Rect>();
        if (drawerOpen) {
            rects.add(new android.graphics.Rect(0, centerY - halfBand, leftEdge, centerY + halfBand));
        } else {
            rects.add(
                new android.graphics.Rect(
                    width - rightEdge, centerY - halfBand, width, centerY + halfBand
                )
            );
        }
        view.setSystemGestureExclusionRects(rects);
        Log.i(
            "ullama",
            "setSystemGestureExclusionRects drawerOpen=" + drawerOpen
                + " w=" + width
                + " h=" + height
                + " edge=" + (drawerOpen ? ("left:" + leftEdge) : ("right:" + rightEdge))
                + " y=[" + (centerY - halfBand) + "," + (centerY + halfBand) + "]"
        );
    }

    @Override
    public void beforeTextChanged(CharSequence s, int start, int count, int after) {}

    @Override
    public void onTextChanged(CharSequence s, int start, int before, int count) {}

    @Override
    public void afterTextChanged(Editable s) {
        if (!updatingText) {
            nativeOnPromptText(s.toString());
        }
    }

    @Override
    public boolean onEditorAction(TextView v, int actionId, KeyEvent event) {
        boolean isEnter = event != null
            && event.getKeyCode() == KeyEvent.KEYCODE_ENTER
            && event.getAction() == KeyEvent.ACTION_DOWN;
        if (actionId == EditorInfo.IME_ACTION_SEND
            || actionId == EditorInfo.IME_ACTION_DONE
            || isEnter) {
            String text = hiddenInput.getText().toString();
            hidePromptKeyboard();
            updatingText = true;
            hiddenInput.setText("");
            updatingText = false;
            nativeOnPromptSubmit(text);
            return true;
        }
        return false;
    }

    private void enqueueAction(int action, String text) {
        synchronized (pendingActions) {
            pendingActions.addLast(action);
            pendingTexts.addLast(text != null ? text : "");
        }
        runOnUiThread(this);
    }

    @Override
    public void run() {
        int action;
        String text;
        synchronized (pendingActions) {
            if (pendingActions.isEmpty()) {
                return;
            }
            action = pendingActions.removeFirst();
            text = pendingTexts.removeFirst();
        }
        if (action == 4 || action == 5) {
            drawerOpen = (action == 4);
            if (getWindow() != null && getWindow().getDecorView() != null) {
                updateSystemGestureExclusion(getWindow().getDecorView());
            }
            return;
        }
        if (action == 3) {
            try {
                Intent intent = new Intent(MediaStore.ACTION_IMAGE_CAPTURE);
                startActivityForResult(intent, CAMERA_REQUEST_CODE);
            } catch (Exception e) {
                Log.e("ullama", "Failed to start camera capture", e);
                nativeOnImageCancel();
            }
            return;
        }
        if (action == 2) {
            try {
                Intent callbackIntent = new Intent(this, UllamaActivity.class);
                callbackIntent.setAction(ACTION_SPEECH_RESULT);
                callbackIntent.addFlags(
                    Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP
                );
                int flags = PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_MUTABLE;
                PendingIntent pending =
                    PendingIntent.getActivity(this, SPEECH_REQUEST_CODE, callbackIntent, flags);

                Intent intent = new Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH);
                intent.putExtra(
                    RecognizerIntent.EXTRA_LANGUAGE_MODEL,
                    RecognizerIntent.LANGUAGE_MODEL_FREE_FORM
                );
                intent.putExtra(RecognizerIntent.EXTRA_PROMPT, text);
                if (pendingSpeechLanguage != null && !pendingSpeechLanguage.isEmpty()) {
                    intent.putExtra(RecognizerIntent.EXTRA_LANGUAGE, pendingSpeechLanguage);
                    intent.putExtra(
                        RecognizerIntent.EXTRA_LANGUAGE_PREFERENCE,
                        pendingSpeechLanguage
                    );
                }
                intent.putExtra(RecognizerIntent.EXTRA_RESULTS_PENDINGINTENT, pending);
                intent.putExtra(
                    RecognizerIntent.EXTRA_RESULTS_PENDINGINTENT_BUNDLE,
                    new Bundle()
                );
                startActivityForResult(intent, SPEECH_REQUEST_CODE);
            } catch (Exception e) {
                Log.e("ullama", "Failed to start speech recognition", e);
                nativeOnSpeechCancel();
            }
            return;
        }

        InputMethodManager imm =
            (InputMethodManager) getSystemService(Context.INPUT_METHOD_SERVICE);
        if (action == 1) {
            updatingText = true;
            hiddenInput.setText(text);
            hiddenInput.setSelection(text.length());
            updatingText = false;
            hiddenInput.requestFocus();
            if (imm != null) {
                imm.showSoftInput(hiddenInput, InputMethodManager.SHOW_IMPLICIT);
            }
        } else {
            if (imm != null) {
                imm.hideSoftInputFromWindow(hiddenInput.getWindowToken(), 0);
            }
            hiddenInput.clearFocus();
        }
    }

    public void showPromptKeyboard(String initialText) {
        enqueueAction(1, initialText);
    }

    public void syncPromptKeyboardText(String text) {
        Runnable update = () -> {
            if (hiddenInput == null) return;
            updatingText = true;
            hiddenInput.setText(text != null ? text : "");
            hiddenInput.setSelection(hiddenInput.length());
            updatingText = false;
        };
        if (android.os.Looper.myLooper() == android.os.Looper.getMainLooper()) {
            update.run();
        } else {
            runOnUiThread(update);
        }
    }

    public void hidePromptKeyboard() {
        enqueueAction(0, "");
    }

    public void launchSpeechRecognition(String prompt, String language) {
        pendingSpeechLanguage = language != null ? language : "";
        enqueueAction(2, prompt);
    }

    public void launchCameraCapture() {
        enqueueAction(3, "");
    }

    public void setDrawerOpen(boolean open) {
        enqueueAction(open ? 4 : 5, "");
    }

    @Override
    public void onBackPressed() {
        Log.i("ullama", "onBackPressed invoked");
        if (!nativeOnBackPressed()) {
            super.onBackPressed();
        }
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) {
            if (getWindow() != null && getWindow().getDecorView() != null) {
                updateSystemGestureExclusion(getWindow().getDecorView());
            }
            String text = readClipboardText();
            if (text != null && !text.isEmpty()) {
                nativeOnClipboardText(text);
            }
        }
    }

    public String readClipboardText() {
        try {
            ClipboardManager clipboard =
                (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
            if (clipboard == null || !clipboard.hasPrimaryClip()) {
                return "";
            }
            ClipData clip = clipboard.getPrimaryClip();
            if (clip == null || clip.getItemCount() == 0) {
                return "";
            }
            CharSequence text = clip.getItemAt(0).coerceToText(this);
            return text != null ? text.toString() : "";
        } catch (Exception e) {
            Log.w("ullama", "Failed to read clipboard", e);
            return "";
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        Log.i("ullama", "onNewIntent action=" + (intent != null ? intent.getAction() : "null"));
        if (intent != null && ACTION_SPEECH_RESULT.equals(intent.getAction())) {
            ArrayList<String> results =
                intent.getStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS);
            Log.i("ullama", "onNewIntent speech EXTRA_RESULTS=" + results);
            if (results != null && !results.isEmpty()) {
                nativeOnSpeechResult(results.get(0));
            } else {
                nativeOnSpeechCancel();
            }
            return;
        }
        setIntent(intent);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        Log.i("ullama", "onActivityResult req=" + requestCode + " res=" + resultCode + " data=" + data);
        if (requestCode == SPEECH_REQUEST_CODE) {
            if (resultCode == RESULT_OK && data != null) {
                ArrayList<String> results =
                    data.getStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS);
                Log.i("ullama", "speech EXTRA_RESULTS=" + results);
                if (results != null && !results.isEmpty()) {
                    nativeOnSpeechResult(results.get(0));
                    return;
                }
            }
            nativeOnSpeechCancel();
            return;
        }
        if (requestCode == CAMERA_REQUEST_CODE) {
            if (resultCode == RESULT_OK && data != null && data.getExtras() != null) {
                Object rawBitmap = data.getExtras().get("data");
                if (rawBitmap instanceof Bitmap) {
                    Bitmap bitmap = (Bitmap) rawBitmap;
                    ByteArrayOutputStream output = new ByteArrayOutputStream();
                    bitmap.compress(Bitmap.CompressFormat.JPEG, 85, output);
                    byte[] jpegBytes = output.toByteArray();
                    Log.i("ullama", "camera captured JPEG bytes=" + jpegBytes.length);
                    nativeOnImageCaptured(jpegBytes);
                    return;
                }
            }
            nativeOnImageCancel();
        }
    }
}
