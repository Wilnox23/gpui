package dev.gpui.android;

import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.graphics.Insets;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.text.InputType;
import android.text.Selection;
import android.text.SpannableStringBuilder;
import android.util.Log;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.RoundedCorner;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.WindowInsets;
import android.view.WindowInsetsAnimation;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.ExtractedText;
import android.view.inputmethod.ExtractedTextRequest;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputContentInfo;
import android.view.inputmethod.InputMethodManager;
import java.io.File;
import java.io.IOException;
import java.util.Arrays;
import java.util.List;

/** The surface GPUI draws on, and the source of its touch, key and keyboard input. */
final class GpuiView extends SurfaceView implements SurfaceHolder.Callback {
    private static final int KEY_ENTER = KeyEvent.KEYCODE_ENTER;

    /** The largest image taken from the keyboard or the clipboard. */
    private static final long MAX_PASTED_BYTES = 50L * 1024 * 1024;

    /** Some keyboards only offer their images when each type is named. */
    private static final String[] IMAGES = {
        "image/*", "image/png", "image/jpeg", "image/webp", "image/gif"
    };

    /** A copy of the focused text field, for Android's stock input connection to work on. */
    private final SpannableStringBuilder editable = new SpannableStringBuilder();

    /** Capitalization, autocorrection, suggestions, action. Null without a focused text field. */
    private int[] options;

    private boolean refreshPosted;
    private boolean keyboardMoving;

    static native void nativeSurfaceChanged(Surface surface, int width, int height);

    static native void nativeSurfaceDestroyed();

    static native void nativeInsets(int[] values);

    static native void nativeTouch(int phase, int pointer, float x, float y, float pressure);

    static native boolean nativeKey(
            boolean down, int code, int character, int meta, boolean repeated);

    static native boolean nativeInputSync(
            String text, int selStart, int selEnd, int composingStart, int composingEnd);

    static native String nativeInputState(int[] state);

    static native void nativePasteFile(String path);

    GpuiView(Context context) {
        super(context);
        setFocusable(true);
        setFocusableInTouchMode(true);
        setDefaultFocusHighlightEnabled(false);
        getHolder().addCallback(this);
        setWindowInsetsAnimationCallback(
                new WindowInsetsAnimation.Callback(
                        WindowInsetsAnimation.Callback.DISPATCH_MODE_STOP) {
                    @Override
                    public void onPrepare(WindowInsetsAnimation animation) {
                        keyboardMoving |= isKeyboard(animation);
                    }

                    @Override
                    public WindowInsets onProgress(
                            WindowInsets insets, List<WindowInsetsAnimation> running) {
                        sendInsets(insets);
                        return insets;
                    }

                    @Override
                    public void onEnd(WindowInsetsAnimation animation) {
                        if (isKeyboard(animation)) {
                            keyboardMoving = false;
                            sendInsets(getRootWindowInsets());
                        }
                    }

                    private boolean isKeyboard(WindowInsetsAnimation animation) {
                        return (animation.getTypeMask() & WindowInsets.Type.ime()) != 0;
                    }
                });
    }

    // Surface

    @Override
    public void surfaceCreated(SurfaceHolder holder) {}

    @Override
    public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {
        nativeSurfaceChanged(holder.getSurface(), width, height);
    }

    @Override
    public void surfaceDestroyed(SurfaceHolder holder) {
        nativeSurfaceDestroyed();
    }

    // Insets

    @Override
    public WindowInsets onApplyWindowInsets(WindowInsets insets) {
        // At the start of an animation this already holds the final state: `onProgress` leads.
        if (!keyboardMoving) {
            sendInsets(insets);
        }
        return WindowInsets.CONSUMED;
    }

    private static void sendInsets(WindowInsets insets) {
        if (insets == null) {
            return;
        }
        Insets bars =
                insets.getInsets(
                        WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
        int keyboard = insets.getInsets(WindowInsets.Type.ime()).bottom;
        nativeInsets(
                new int[] {
                    bars.left,
                    bars.top,
                    bars.right,
                    bars.bottom,
                    keyboard,
                    radius(insets, 0),
                    radius(insets, 1),
                    radius(insets, 2),
                    radius(insets, 3)
                });
    }

    /** {@code position} is one of RoundedCorner's constants: clockwise from the top left. */
    private static int radius(WindowInsets insets, int position) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) {
            return 0;
        }
        RoundedCorner corner = insets.getRoundedCorner(position);
        return corner == null ? 0 : corner.getRadius();
    }

    // Touch and keys

    @Override
    public boolean onTouchEvent(MotionEvent event) {
        int index = event.getActionIndex();
        switch (event.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
            case MotionEvent.ACTION_POINTER_DOWN:
                touch(0, event, index);
                return true;
            case MotionEvent.ACTION_MOVE:
                for (int i = 0; i < event.getPointerCount(); i++) {
                    touch(1, event, i);
                }
                return true;
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_POINTER_UP:
                touch(2, event, index);
                return true;
            case MotionEvent.ACTION_CANCEL:
                for (int i = 0; i < event.getPointerCount(); i++) {
                    touch(3, event, i);
                }
                return true;
            default:
                return super.onTouchEvent(event);
        }
    }

    private static void touch(int phase, MotionEvent event, int index) {
        nativeTouch(
                phase,
                event.getPointerId(index),
                event.getX(index),
                event.getY(index),
                event.getPressure(index));
    }

    @Override
    public boolean onKeyDown(int code, KeyEvent event) {
        return key(true, event) || super.onKeyDown(code, event);
    }

    @Override
    public boolean onKeyUp(int code, KeyEvent event) {
        return key(false, event) || super.onKeyUp(code, event);
    }

    private static boolean key(boolean down, KeyEvent event) {
        if (event.isSystem()) {
            return false;
        }
        return nativeKey(
                down,
                event.getKeyCode(),
                event.getUnicodeChar(),
                event.getMetaState(),
                event.getRepeatCount() > 0);
    }

    // Keyboard

    private InputMethodManager keyboard() {
        return getContext().getSystemService(InputMethodManager.class);
    }

    void showKeyboard() {
        refreshInput();
        requestFocus();
        keyboard().showSoftInput(this, 0);
    }

    void hideKeyboard() {
        keyboard().hideSoftInputFromWindow(getWindowToken(), 0);
    }

    /** The application changed the focused field, its text or its selection. */
    void inputChanged() {
        if (!refreshPosted) {
            refreshPosted = true;
            post(
                    () -> {
                        refreshPosted = false;
                        refreshInput();
                    });
        }
    }

    private void refreshInput() {
        int[] state = new int[8];
        String text = nativeInputState(state);
        if (text == null) {
            if (options != null) {
                options = null;
                editable.clear();
                keyboard().restartInput(this);
            }
            return;
        }
        int[] newOptions = Arrays.copyOfRange(state, 4, 8);
        boolean restart = !Arrays.equals(options, newOptions);
        options = newOptions;
        if (!text.contentEquals(editable)) {
            BaseInputConnection.removeComposingSpans(editable);
            editable.replace(0, editable.length(), text);
            restart = true;
        }
        boolean moved =
                Selection.getSelectionStart(editable) != state[0]
                        || Selection.getSelectionEnd(editable) != state[1];
        Selection.setSelection(editable, state[0], state[1]);
        if (restart) {
            keyboard().restartInput(this);
        } else if (moved) {
            reportSelection();
        }
    }

    private void reportSelection() {
        keyboard()
                .updateSelection(
                        this,
                        Selection.getSelectionStart(editable),
                        Selection.getSelectionEnd(editable),
                        BaseInputConnection.getComposingSpanStart(editable),
                        BaseInputConnection.getComposingSpanEnd(editable));
    }

    @Override
    public boolean onCheckIsTextEditor() {
        return options != null;
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo info) {
        if (options == null) {
            return null;
        }
        int type = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_MULTI_LINE;
        switch (options[0]) {
            case 1:
                type |= InputType.TYPE_TEXT_FLAG_CAP_WORDS;
                break;
            case 2:
                type |= InputType.TYPE_TEXT_FLAG_CAP_SENTENCES;
                break;
            case 3:
                type |= InputType.TYPE_TEXT_FLAG_CAP_CHARACTERS;
                break;
            default:
                break;
        }
        if (options[1] != 0) {
            type |= InputType.TYPE_TEXT_FLAG_AUTO_CORRECT;
        }
        if (options[2] == 0) {
            type |= InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
        }
        info.inputType = type;
        info.imeOptions = action(options[3]) | EditorInfo.IME_FLAG_NO_FULLSCREEN;
        info.initialSelStart = Selection.getSelectionStart(editable);
        info.initialSelEnd = Selection.getSelectionEnd(editable);
        info.setInitialSurroundingText(editable);
        info.contentMimeTypes = IMAGES;
        return new Connection();
    }

    private static int action(int action) {
        switch (action) {
            case 2:
                return EditorInfo.IME_ACTION_DONE;
            case 3:
                return EditorInfo.IME_ACTION_GO;
            case 4:
                return EditorInfo.IME_ACTION_NEXT;
            case 5:
                return EditorInfo.IME_ACTION_PREVIOUS;
            case 6:
                return EditorInfo.IME_ACTION_SEARCH;
            case 7:
                return EditorInfo.IME_ACTION_SEND;
            default:
                return EditorInfo.IME_ACTION_NONE | EditorInfo.IME_FLAG_NO_ENTER_ACTION;
        }
    }

    /** Pastes an image another application shares, then runs {@code done}. */
    private void pasteImage(Uri uri, Runnable done) {
        Context context = getContext();
        new Thread(
                        () -> {
                            try {
                                File dir = new File(context.getCacheDir(), "pasted");
                                File copy = Content.copy(context, uri, dir, MAX_PASTED_BYTES);
                                post(() -> nativePasteFile(copy.getPath()));
                            } catch (IOException e) {
                                Log.w("gpui", "image not pasted", e);
                            } finally {
                                done.run();
                            }
                        })
                .start();
    }

    /** The image in the clipboard, if that is what it holds. */
    private Uri copiedImage() {
        ClipData clip = getContext().getSystemService(ClipboardManager.class).getPrimaryClip();
        boolean image =
                clip != null
                        && clip.getItemCount() > 0
                        && clip.getDescription().hasMimeType("image/*");
        return image ? clip.getItemAt(0).getUri() : null;
    }

    /** Applies the keyboard's edits to {@link #editable}, then hands the result to GPUI. */
    private final class Connection extends BaseInputConnection {
        private int batches;

        Connection() {
            super(GpuiView.this, true);
        }

        @Override
        public SpannableStringBuilder getEditable() {
            return editable;
        }

        private boolean sync(boolean result) {
            if (batches == 0) {
                boolean same =
                        nativeInputSync(
                                editable.toString(),
                                Selection.getSelectionStart(editable),
                                Selection.getSelectionEnd(editable),
                                getComposingSpanStart(editable),
                                getComposingSpanEnd(editable));
                if (same) {
                    reportSelection();
                } else {
                    inputChanged();
                }
            }
            return result;
        }

        @Override
        public boolean beginBatchEdit() {
            batches++;
            return true;
        }

        @Override
        public boolean endBatchEdit() {
            if (batches > 0 && --batches == 0) {
                sync(true);
            }
            return batches > 0;
        }

        @Override
        public boolean commitText(CharSequence text, int cursor) {
            if ("\n".contentEquals(text)) {
                return enter();
            }
            return sync(super.commitText(text, cursor));
        }

        /** The application decides what Enter does, as with a hardware keyboard. */
        private boolean enter() {
            finishComposingText();
            nativeKey(true, KEY_ENTER, 0, 0, false);
            nativeKey(false, KEY_ENTER, 0, 0, false);
            return true;
        }

        @Override
        public boolean performEditorAction(int action) {
            return enter();
        }

        @Override
        public boolean setComposingText(CharSequence text, int cursor) {
            return sync(super.setComposingText(text, cursor));
        }

        @Override
        public boolean setComposingRegion(int start, int end) {
            return sync(super.setComposingRegion(start, end));
        }

        @Override
        public boolean finishComposingText() {
            return sync(super.finishComposingText());
        }

        @Override
        public boolean deleteSurroundingText(int before, int after) {
            return sync(super.deleteSurroundingText(before, after));
        }

        @Override
        public boolean deleteSurroundingTextInCodePoints(int before, int after) {
            return sync(super.deleteSurroundingTextInCodePoints(before, after));
        }

        @Override
        public boolean setSelection(int start, int end) {
            return sync(super.setSelection(start, end));
        }

        @Override
        public boolean performContextMenuAction(int id) {
            if (id == android.R.id.selectAll) {
                return control(KeyEvent.KEYCODE_A);
            } else if (id == android.R.id.cut) {
                return control(KeyEvent.KEYCODE_X);
            } else if (id == android.R.id.copy) {
                return control(KeyEvent.KEYCODE_C);
            } else if (id == android.R.id.paste || id == android.R.id.pasteAsPlainText) {
                Uri image = copiedImage();
                if (image != null) {
                    pasteImage(image, () -> {});
                    return true;
                }
                return control(KeyEvent.KEYCODE_V);
            }
            return false;
        }

        @Override
        public boolean commitContent(InputContentInfo content, int flags, Bundle options) {
            if ((flags & InputConnection.INPUT_CONTENT_GRANT_READ_URI_PERMISSION) != 0) {
                try {
                    content.requestPermission();
                } catch (RuntimeException e) {
                    Log.w("gpui", "image not given by the keyboard", e);
                    return false;
                }
            }
            pasteImage(content.getContentUri(), content::releasePermission);
            return true;
        }

        private boolean control(int code) {
            return nativeKey(true, code, 0, KeyEvent.META_CTRL_ON, false);
        }

        @Override
        public ExtractedText getExtractedText(ExtractedTextRequest request, int flags) {
            ExtractedText extracted = new ExtractedText();
            extracted.text = editable.toString();
            extracted.partialStartOffset = -1;
            extracted.partialEndOffset = -1;
            extracted.selectionStart = Selection.getSelectionStart(editable);
            extracted.selectionEnd = Selection.getSelectionEnd(editable);
            return extracted;
        }
    }
}
