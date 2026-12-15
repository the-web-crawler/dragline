package com.twc.dragline

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.content.Context
import android.graphics.Path
import android.graphics.PixelFormat
import android.graphics.Point
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.view.KeyEvent
import android.view.View
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import org.json.JSONObject

/**
 * The accessibility service does two jobs: it performs the desktop's taps, swipes and
 * typing on this phone, and it notices when something is copied so the clipboard can
 * follow (Android lets only a focused window read the clipboard, and this service may
 * briefly own one).
 */
class ControlService : AccessibilityService() {
    companion object {
        @Volatile var instance: ControlService? = null

        fun handle(peer: String, t: String, h: JSONObject) {
            val s = instance
            if (!Hub.gate(peer, h, "control", s != null, "Controlling the phone")) return
            Hub.main.post { try { s!!.perform(t, h) } catch (e: Exception) {} }
        }
    }

    private var lastClipProbe = 0L
    // "Copy", "Copied to clipboard", "Cut", and the same in a few other languages; as whole
    // words, so that "shortcut" or "copyright" is not taken for one.
    private val copyWords = Regex("""\b(copy|copied|cut|copiado|copiar|copié|copiato|kopi\w*)\b""")

    override fun onServiceConnected() {
        instance = this
        Hub.init(this)
        ConnectionService.ensure(this)
        Hub.io.execute { Hub.sendInfo() }
    }

    override fun onUnbind(intent: android.content.Intent?): Boolean { instance = null; Hub.io.execute { Hub.sendInfo() }; return super.onUnbind(intent) }
    override fun onInterrupt() {}

    override fun onAccessibilityEvent(e: AccessibilityEvent) {
        if (!Hub.started) return
        // Looking at the clipboard takes the keyboard away from whatever is being typed into for
        // a moment, and Android announces the look with a toast if the clipboard is new. So
        // this has to be right about a copy having happened, not merely suspicious.
        val why = when (e.eventType) {
            // Android 13+ shows a clipboard preview from the system UI whenever anything is copied.
            AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED -> if (Build.VERSION.SDK_INT >= 33 && e.packageName == "com.android.systemui" &&
                (e.className?.toString()?.contains("clipboard", true) == true || isClipboardPreview(e))) "copy preview" else null
            // A "Copy" button, or the system saying "Copied".
            AccessibilityEvent.TYPE_VIEW_CLICKED -> if (saysCopy(e)) "tap in ${e.packageName}" else null
            AccessibilityEvent.TYPE_ANNOUNCEMENT -> if (saysCopy(e)) "announcement by ${e.packageName}" else null
            // Toasts arrive as this, and so does every notification. A notification that has
            // the word "copy" in it is somebody's message, not a copy.
            AccessibilityEvent.TYPE_NOTIFICATION_STATE_CHANGED -> if (e.parcelableData !is android.app.Notification && saysCopy(e)) "toast by ${e.packageName}" else null
            else -> null
        } ?: return
        // What this app put there itself (the computer's clipboard arriving) is not news.
        if (SystemClock.elapsedRealtime() - Clip.selfSetAt < 3000) return
        probeClipboard(why)
    }

    private fun saysCopy(e: AccessibilityEvent): Boolean {
        val words = (e.text.joinToString(" ") + " " + (e.contentDescription ?: "")).trim().lowercase()
        return words.length in 3..60 && copyWords.containsMatchIn(words)
    }

    /**
     * Whether a system UI window that just appeared is the clipboard preview. Other system
     * windows come and go all the time (volume, screenshots, the edge of the shade), so the
     * window is asked what it holds: the preview's views are all named clipboard-something.
     */
    private fun isClipboardPreview(e: AccessibilityEvent): Boolean {
        val root = try { e.source } catch (x: Exception) { null } ?: return false
        var seen = 0
        fun look(n: AccessibilityNodeInfo, depth: Int): Boolean {
            if (n.viewIdResourceName?.contains("clipboard", true) == true || n.className?.toString()?.contains("clipboard", true) == true) return true
            if (depth >= 4) return false
            for (i in 0 until n.childCount) {
                if (++seen > 40) return false
                val c = try { n.getChild(i) } catch (x: Exception) { null } ?: continue
                if (look(c, depth + 1)) return true
            }
            return false
        }
        return try { look(root, 0) } catch (x: Exception) { false }
    }

    /** Puts up an invisible window, which makes this app the focused one for a moment, and reads the clipboard there. */
    private fun probeClipboard(why: String) {
        val now = SystemClock.elapsedRealtime()
        if (now - lastClipProbe < 600 || Hub.upPeers().isEmpty()) return
        lastClipProbe = now
        Hub.main.postDelayed({
            val wm = getSystemService(Context.WINDOW_SERVICE) as WindowManager
            var done = false
            val v = object : View(this) {
                override fun onWindowFocusChanged(hasWindowFocus: Boolean) {
                    super.onWindowFocusChanged(hasWindowFocus)
                    if (hasWindowFocus && !done) {
                        done = true
                        val r = try { Clip.readAndSend(this@ControlService, false) } catch (e: Exception) { "$e" }
                        Clip.report("Looked at the clipboard ($why): $r")
                        post { try { wm.removeView(this) } catch (e: Exception) {} }
                    }
                }
            }
            val lp = WindowManager.LayoutParams(1, 1, WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
                WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL or WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS, PixelFormat.TRANSLUCENT)
            try {
                wm.addView(v, lp)
                // Never leave it behind, focused or not.
                Hub.main.postDelayed({ if (!done) { done = true; try { wm.removeView(v) } catch (e: Exception) {} } }, 800)
            } catch (e: Exception) {}
        }, 200)
    }

    private fun size(): Point {
        val p = Point()
        @Suppress("DEPRECATION")
        (getSystemService(Context.WINDOW_SERVICE) as WindowManager).defaultDisplay.getRealSize(p)
        return p
    }

    private fun perform(t: String, h: JSONObject) {
        when (t) {
            "pin.tap" -> {
                val s = size()
                val path = Path().apply { moveTo((h.optDouble("x") * s.x).toFloat(), (h.optDouble("y") * s.y).toFloat()) }
                dispatchGesture(GestureDescription.Builder().addStroke(GestureDescription.StrokeDescription(path, 0, 60)).build(), null, null)
            }
            "pin.swipe" -> {
                val pts = h.optJSONArray("pts") ?: return
                if (pts.length() == 0) return
                val s = size()
                val path = Path()
                var dur = 60L
                for (i in 0 until pts.length()) {
                    val p = pts.getJSONArray(i)
                    val x = (p.getDouble(0) * s.x).toFloat().coerceIn(0f, s.x - 1f); val y = (p.getDouble(1) * s.y).toFloat().coerceIn(0f, s.y - 1f)
                    if (i == 0) path.moveTo(x, y) else path.lineTo(x, y)
                    dur = maxOf(dur, p.optLong(2, 0))
                }
                dispatchGesture(GestureDescription.Builder().addStroke(GestureDescription.StrokeDescription(path, 0, dur.coerceIn(30, 10_000))).build(), null, null)
            }
            "pin.key" -> when (h.optString("k")) {
                "back" -> performGlobalAction(GLOBAL_ACTION_BACK)
                "home" -> performGlobalAction(GLOBAL_ACTION_HOME)
                "recents" -> performGlobalAction(GLOBAL_ACTION_RECENTS)
                "notifications" -> performGlobalAction(GLOBAL_ACTION_NOTIFICATIONS)
                "quick" -> performGlobalAction(GLOBAL_ACTION_QUICK_SETTINGS)
                "power" -> performGlobalAction(GLOBAL_ACTION_POWER_DIALOG)
                "lock" -> if (Build.VERSION.SDK_INT >= 28) performGlobalAction(GLOBAL_ACTION_LOCK_SCREEN)
                "enter" -> key(KeyEvent.KEYCODE_ENTER)
                "backspace" -> key(KeyEvent.KEYCODE_DEL)
            }
            "pin.text" -> type(h.optString("text"))
        }
    }

    private fun focused(): AccessibilityNodeInfo? = try { findFocus(AccessibilityNodeInfo.FOCUS_INPUT) } catch (e: Exception) { null }

    private fun type(text: String) {
        if (text.isEmpty()) return
        if (Build.VERSION.SDK_INT >= 33) {
            val ic = inputMethod?.currentInputConnection
            if (ic != null) { ic.commitText(text, 1, null); return }
        }
        // Older Android: rewrite the focused field's whole text.
        val node = focused() ?: return
        val shown = if (Build.VERSION.SDK_INT >= 26 && node.isShowingHintText) "" else node.text?.toString() ?: ""
        node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, Bundle().apply { putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, shown + text) })
    }

    private fun key(code: Int) {
        if (Build.VERSION.SDK_INT >= 33) {
            val ic = inputMethod?.currentInputConnection
            if (ic != null) {
                val now = SystemClock.uptimeMillis()
                ic.sendKeyEvent(KeyEvent(now, now, KeyEvent.ACTION_DOWN, code, 0)); ic.sendKeyEvent(KeyEvent(now, now, KeyEvent.ACTION_UP, code, 0))
                return
            }
        }
        val node = focused() ?: return
        if (code == KeyEvent.KEYCODE_DEL) {
            val shown = if (Build.VERSION.SDK_INT >= 26 && node.isShowingHintText) "" else node.text?.toString() ?: ""
            if (shown.isNotEmpty()) node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, Bundle().apply { putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, shown.dropLast(1)) })
        } else if (Build.VERSION.SDK_INT >= 30) node.performAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER.id)
    }
}
