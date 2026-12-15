package com.twc.dragline

import android.content.Context
import android.text.InputType
import android.text.Selection
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.view.inputmethod.TextAttribute
import android.webkit.WebView

/**
 * The terminal's web view, with the on-screen keyboard taken away from the page.
 *
 * A keyboard such as Gboard does not only type: it composes a word, rewrites it as it
 * guesses, and replaces whole words when a suggestion is tapped. The page's text box
 * cannot turn that into keystrokes (a replaced word arrived as that word typed again,
 * after the old one). So the keyboard talks to [TermInput] here instead, and hardware
 * keys still go to the page.
 */
class TermView(ctx: Context) : WebView(ctx) {
    /** Text for the shell: characters, and DEL for each one to take back. */
    var onTyped: (String) -> Unit = {}
    /** Whether Ctrl or Alt from the key row is waiting for the next key. */
    var armed: () -> Boolean = { false }
    private var input: TermInput? = null

    override fun onCreateInputConnection(out: EditorInfo): InputConnection? {
        // The page still decides whether there is anything to type into.
        super.onCreateInputConnection(out) ?: return null
        // Plain text: suggestions, but no auto-correction and no capital after a full stop.
        out.inputType = InputType.TYPE_CLASS_TEXT
        out.imeOptions = EditorInfo.IME_ACTION_NONE or EditorInfo.IME_FLAG_NO_ENTER_ACTION or
            EditorInfo.IME_FLAG_NO_FULLSCREEN or EditorInfo.IME_FLAG_NO_EXTRACT_UI
        out.initialSelStart = 0; out.initialSelEnd = 0; out.initialCapsMode = 0
        return TermInput(this).also { input = it }
    }

    /**
     * Something other than the keyboard changed the shell's line (a key from the key row,
     * a paste, a hardware key), so what the keyboard thinks it typed is no longer the end
     * of that line.
     */
    fun forget() { input?.reset() }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (event.action == KeyEvent.ACTION_DOWN && !event.isSystem) forget()
        return super.dispatchKeyEvent(event)
    }
}

/**
 * Gives the keyboard an ordinary text buffer to edit however it likes, and after each
 * edit sends the shell the difference: a DEL for every character that went away from
 * the end, then the new ending. A tapped suggestion, a correction, or a swipe-typed
 * word all come out as what a person would have typed to make the same change.
 *
 * The buffer is the tail of the shell's line as far as the keyboard knows it. It is
 * emptied whenever that stops being true: Enter, Tab, arrows, anything with Ctrl.
 */
private class TermInput(private val view: TermView) : BaseInputConnection(view, true) {
    private val imm = view.context.getSystemService(InputMethodManager::class.java)
    /** The buffer as the shell has it. */
    private var sent = ""
    private var depth = 0
    private val buf: android.text.Editable get() = editable!!

    private inline fun edit(change: () -> Boolean): Boolean {
        depth++
        val r = try { change() } finally { depth-- }
        if (depth == 0) sync()
        return r
    }

    override fun beginBatchEdit(): Boolean { depth++; return true }
    override fun endBatchEdit(): Boolean {
        if (depth > 0 && --depth == 0) sync()
        return depth > 0
    }

    override fun commitText(text: CharSequence?, newCursorPosition: Int) = edit { super.commitText(text, newCursorPosition) }
    override fun setComposingText(text: CharSequence?, newCursorPosition: Int) = edit { super.setComposingText(text, newCursorPosition) }
    override fun finishComposingText() = edit { super.finishComposingText() }
    override fun setComposingRegion(start: Int, end: Int) = edit { super.setComposingRegion(start, end) }
    override fun setSelection(start: Int, end: Int) = edit { super.setSelection(start, end) }
    override fun deleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int) = edit { super.deleteSurroundingTextInCodePoints(beforeLength, afterLength) }
    override fun replaceText(start: Int, end: Int, text: CharSequence, newCursorPosition: Int, textAttribute: TextAttribute?) =
        edit { super.replaceText(start, end, text, newCursorPosition, textAttribute) }

    override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
        // Asked to delete more than is held here: the rest is text the shell already had.
        val held = Selection.getSelectionStart(buf).coerceAtLeast(0)
        val r = edit { super.deleteSurroundingText(beforeLength, afterLength) }
        if (beforeLength > held) view.onTyped(DEL.repeat((beforeLength - held).coerceAtMost(64)))
        return r
    }

    override fun performEditorAction(actionCode: Int): Boolean { view.onTyped("\r"); reset(); return true }

    override fun sendKeyEvent(event: KeyEvent): Boolean {
        val down = event.action == KeyEvent.ACTION_DOWN
        val plain = !event.isCtrlPressed && !event.isAltPressed && !event.isMetaPressed
        val c = event.unicodeChar
        when {
            !plain -> {}
            event.keyCode == KeyEvent.KEYCODE_DEL -> { if (down) backspace(); return true }
            event.keyCode == KeyEvent.KEYCODE_ENTER || event.keyCode == KeyEvent.KEYCODE_NUMPAD_ENTER -> {
                if (down) { view.onTyped("\r"); reset() }
                return true
            }
            c != 0 && c and KeyCharacterMap.COMBINING_ACCENT == 0 && !Character.isISOControl(c) -> {
                if (down) edit { super.finishComposingText(); super.commitText(String(Character.toChars(c)), 1) }
                return true
            }
        }
        // Arrows, Tab, Escape, Ctrl with a letter: the page knows what the terminal wants for those.
        reset()
        return super.sendKeyEvent(event)
    }

    private fun backspace() {
        val e = buf
        if (e.isEmpty()) { view.onTyped(DEL); return }
        edit {
            val a = Selection.getSelectionStart(e); val b = Selection.getSelectionEnd(e)
            when {
                a >= 0 && a != b -> e.delete(minOf(a, b), maxOf(a, b))
                a > 0 -> e.delete(Character.offsetByCodePoints(e, a, -1), a)
                else -> e.delete(Character.offsetByCodePoints(e, e.length, -1), e.length)
            }
            true
        }
    }

    /** Sends the shell whatever turns the line it has into the buffer as it is now. */
    private fun sync() {
        val e = buf
        val now = e.toString()
        var same = 0
        val most = minOf(now.length, sent.length)
        while (same < most && now[same] == sent[same]) same++
        // Never cut a character in half.
        if (same > 0 && Character.isHighSurrogate(now[same - 1])) same--
        val out = StringBuilder()
        repeat(sent.codePointCount(same, sent.length)) { out.append(DEL) }
        out.append(now, same, now.length)
        sent = now
        val line = now.indexOf('\n') >= 0
        // With Ctrl or Alt waiting, this was a command to the shell and not text on its line.
        val command = out.isNotEmpty() && view.armed()
        if (out.isNotEmpty()) view.onTyped(out.toString().replace('\n', '\r'))
        if (line || command || now.length > 2000) reset()
        else imm.updateSelection(view, Selection.getSelectionStart(e), Selection.getSelectionEnd(e), getComposingSpanStart(e), getComposingSpanEnd(e))
    }

    fun reset() {
        val e = buf
        sent = ""
        if (e.isEmpty()) return
        e.clear()
        // The keyboard keeps its own copy of the text; this makes it look again.
        imm.restartInput(view)
    }

    private companion object { const val DEL = "\u007f" }
}
