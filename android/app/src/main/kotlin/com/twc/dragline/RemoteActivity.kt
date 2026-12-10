package com.twc.dragline

import android.app.Activity
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.RectF
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.text.InputType
import android.util.Log
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowManager
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.PopupMenu
import android.widget.TextView
import com.twc.dragline.core.Core
import com.twc.dragline.input.BUTTON_LEFT
import com.twc.dragline.input.BUTTON_MIDDLE
import com.twc.dragline.input.BUTTON_RIGHT
import com.twc.dragline.input.Gestures
import com.twc.dragline.input.Keys
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.LinkedBlockingDeque
import java.util.concurrent.TimeUnit
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/** Sends input to one desktop and remembers what is held down, so it can always let go. */
class DesktopInput(val peer: String) {
    private val keysDown = HashSet<Int>()
    private var mask = 0

    fun move(dx: Float, dy: Float) { Hub.send(peer, jo("t" to "in.move", "dx" to dx.toDouble(), "dy" to dy.toDouble()), null, Core.FAST) }
    fun abs(x: Float, y: Float) { Hub.send(peer, jo("t" to "in.abs", "x" to x.toDouble(), "y" to y.toDouble()), null, Core.FAST) }
    fun scroll(dx: Int, dy: Int) { Hub.send(peer, jo("t" to "in.scroll", "dx" to dx, "dy" to dy), null, Core.FAST) }

    @Synchronized fun buttons(newMask: Int) {
        for ((bit, b) in listOf(BUTTON_LEFT to 0, BUTTON_RIGHT to 1, BUTTON_MIDDLE to 2)) {
            val was = mask and bit != 0; val now = newMask and bit != 0
            if (was != now) Hub.send(peer, jo("t" to "in.btn", "b" to b, "down" to now), null, Core.RELIABLE, 3)
        }
        mask = newMask
    }

    @Synchronized fun key(code: Int, down: Boolean) {
        if (code <= 0) return
        if (down) keysDown.add(code) else if (!keysDown.remove(code)) return
        Hub.send(peer, jo("t" to "in.key", "code" to code, "down" to down), null, Core.RELIABLE, 3)
    }

    fun tap(code: Int, mods: Collection<Int> = emptyList()) {
        for (m in mods) key(m, true)
        key(code, true); key(code, false)
        for (m in mods.reversed()) key(m, false)
    }

    fun text(s: String) { if (s.isNotEmpty()) Hub.send(peer, jo("t" to "in.text", "text" to s), null, Core.RELIABLE, 5) }

    /** Nothing may stay pressed on the desktop when we stop looking. */
    @Synchronized fun releaseAll() {
        for (k in keysDown.toList()) Hub.send(peer, jo("t" to "in.key", "code" to k, "down" to false), null, Core.RELIABLE, 3)
        keysDown.clear()
        buttons(0)
    }
}

/**
 * The touchpad and keyboard for a desktop, and optionally its screen behind them.
 * Extras: `peer` (device id), `screen` (show the desktop's screen).
 */
class RemoteActivity : Activity(), Gestures.Output {
    private lateinit var look: Look
    private lateinit var peer: String
    private lateinit var remote: DesktopInput
    private var showScreen = false
    private lateinit var root: FrameLayout
    private lateinit var input: InputView
    private var surface: SurfaceView? = null
    private lateinit var status: TextView
    private lateinit var keysBar: HorizontalScrollView
    private lateinit var keysRow: LinearLayout
    private var fkeys = false
    private val cfg = Gestures.Config()
    private val gestures = Gestures(this, cfg)
    private val latched = LinkedHashSet<Int>()
    private val latchButtons = HashMap<Int, TextView>()
    private var keyboardShown = false

    // Screen viewing.
    private var codec: MediaCodec? = null
    private var codecThread: HandlerThread? = null
    private val freeInputs = LinkedBlockingDeque<Int>()
    @Volatile private var waitingKey = true
    @Volatile private var lastKeyAsk = 0L
    @Volatile private var videoW = 0
    @Volatile private var videoH = 0
    @Volatile private var streaming = false
    private var outputs: List<String> = emptyList()
    private var output: String? = null
    private val videoRect = RectF()
    private var starting = false

    private val uiListener: (String, JSONObject?) -> Unit = { topic, _ -> if (topic == "peers") onPeers() }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Hub.init(this)
        look = Look(this)
        peer = intent.getStringExtra("peer") ?: Hub.upPeers().firstOrNull()?.id ?: Hub.peers.firstOrNull()?.id ?: run { finish(); return }
        showScreen = intent.getBooleanExtra("screen", false)
        remote = DesktopInput(peer)
        val p = Hub.prefs
        cfg.direct = showScreen && p.getBoolean("direct", false)
        cfg.natural = p.getBoolean("natural", true)
        cfg.speed = p.getFloat("speed", 1f)
        cfg.slop = look.dp(8).toFloat()
        cfg.scrollStep = look.dp(18).toFloat()

        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        window.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE or WindowManager.LayoutParams.SOFT_INPUT_STATE_HIDDEN)
        val bg = if (showScreen) Color.BLACK else look.bg
        window.statusBarColor = bg; window.navigationBarColor = bg

        root = FrameLayout(this).apply { setBackgroundColor(bg); fitsSystemWindows = true }
        if (showScreen) {
            surface = SurfaceView(this).also { sv ->
                root.addView(sv, FrameLayout.LayoutParams(1, 1, Gravity.CENTER))
                sv.holder.addCallback(object : SurfaceHolder.Callback {
                    override fun surfaceCreated(h: SurfaceHolder) { startScreen() }
                    override fun surfaceChanged(h: SurfaceHolder, f: Int, w: Int, hh: Int) {}
                    override fun surfaceDestroyed(h: SurfaceHolder) { stopScreen(true) }
                })
            }
        }
        input = InputView(this)
        root.addView(input, FrameLayout.LayoutParams(FILL, FILL))

        val fg = if (showScreen) Color.WHITE else look.ink
        val bar = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL; setPadding(look.dp(8), look.dp(6), look.dp(8), look.dp(6)) }
        fun chip(label: String, onClick: (View) -> Unit) = TextView(this).apply {
            text = label; textSize = 14f; setTextColor(fg); gravity = Gravity.CENTER
            background = look.round(if (showScreen) 0x66000000 else look.card, 20f, if (showScreen) 0x55FFFFFF else look.line)
            setPadding(look.dp(14), look.dp(8), look.dp(14), look.dp(8)); minHeight = look.dp(40)
            setOnClickListener(onClick)
        }
        bar.add(chip("Close") { finish() }, WRAP)
        status = TextView(this).apply { textSize = 13f; setTextColor(if (showScreen) 0xCCFFFFFF.toInt() else look.dim); setPadding(look.dp(12), 0, look.dp(8), 0); maxLines = 1 }
        bar.add(status, 0, WRAP, 1f)
        bar.add(chip("Keyboard") { toggleKeyboard() }, WRAP)
        bar.add(chip("More") { menu(it) }, WRAP, left = 8)
        root.addView(bar, FrameLayout.LayoutParams(FILL, WRAP, Gravity.TOP))

        keysRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL; setPadding(look.dp(4), look.dp(4), look.dp(4), look.dp(4)) }
        keysBar = HorizontalScrollView(this).apply {
            isHorizontalScrollBarEnabled = false; setBackgroundColor(if (showScreen) 0xCC101214.toInt() else look.card)
            addView(keysRow); visibility = View.GONE
        }
        root.addView(keysBar, FrameLayout.LayoutParams(FILL, WRAP, Gravity.BOTTOM))
        buildKeys()
        setContentView(root)
        root.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ -> layoutVideo() }
        input.requestFocus()
        onPeers()
    }

    override fun onStart() { super.onStart(); Hub.listeners += uiListener; ConnectionService.ensure(this) }

    override fun onStop() {
        Hub.listeners -= uiListener
        remote.releaseAll()
        gestures.touch(Gestures.Action.CANCEL, 0, IntArray(0), FloatArray(0), FloatArray(0), 0, SystemClock.uptimeMillis())
        super.onStop()
    }

    override fun onDestroy() { stopScreen(true); super.onDestroy() }

    private fun onPeers() {
        val p = Hub.peers.firstOrNull { it.id == peer }
        val base = when {
            p == null -> "Not paired"
            !p.up -> "${p.name}: reconnecting…"
            else -> "${p.name} · ${rungName(p.rung)}" + (p.rtt?.let { " · $it ms" } ?: "")
        }
        status.text = base
        if (p?.up == true && showScreen && !streaming && !starting && surface?.holder?.surface?.isValid == true) startScreen()
        if (p?.up != true) streaming = false
    }

    // ---- menu ----

    private fun menu(anchor: View) {
        val m = PopupMenu(this, anchor)
        val p = Hub.prefs
        if (showScreen) m.menu.add(if (cfg.direct) "Use as trackpad" else "Touch the screen directly").setOnMenuItemClickListener {
            cfg.direct = !cfg.direct; p.edit().putBoolean("direct", cfg.direct).apply(); true
        }
        val speeds = listOf("Pointer: slow" to 0.6f, "Pointer: normal" to 1f, "Pointer: fast" to 1.6f)
        for ((label, v) in speeds) m.menu.add((if (abs(cfg.speed - v) < 0.01f) "● " else "○ ") + label).setOnMenuItemClickListener {
            cfg.speed = v; p.edit().putFloat("speed", v).apply(); true
        }
        m.menu.add((if (cfg.natural) "☑ " else "☐ ") + "Natural scrolling").setOnMenuItemClickListener {
            cfg.natural = !cfg.natural; p.edit().putBoolean("natural", cfg.natural).apply(); true
        }
        m.menu.add((if (p.getBoolean("ralt_super", false)) "☑ " else "☐ ") + "Right Alt is Super").setOnMenuItemClickListener {
            p.edit().putBoolean("ralt_super", !p.getBoolean("ralt_super", false)).apply(); true
        }
        m.menu.add((if (p.getBoolean("rshift_esc", false)) "☑ " else "☐ ") + "Right Shift is Escape").setOnMenuItemClickListener {
            p.edit().putBoolean("rshift_esc", !p.getBoolean("rshift_esc", false)).apply(); true
        }
        if (showScreen && outputs.size > 1) for (o in outputs) m.menu.add((if (o == output) "● " else "○ ") + "Screen: $o").setOnMenuItemClickListener {
            output = o; stopScreen(true); startScreen(); true
        }
        m.show()
    }

    // ---- extra keys ----

    private fun buildKeys() {
        keysRow.removeAllViews(); latchButtons.clear()
        fun key(label: String, onClick: () -> Unit): TextView = TextView(this).apply {
            text = label; textSize = 14f; gravity = Gravity.CENTER; setTextColor(if (showScreen) Color.WHITE else look.ink)
            background = look.round(if (showScreen) 0xFF2A2E35.toInt() else look.bg, 8f)
            minWidth = look.dp(46); minHeight = look.dp(40); setPadding(look.dp(10), 0, look.dp(10), 0)
            setOnClickListener { performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP); onClick() }
            keysRow.addView(this, LinearLayout.LayoutParams(WRAP, WRAP).apply { marginEnd = look.dp(4) })
        }
        fun plain(label: String, code: Int) = key(label) { pressWithLatched(code) }
        fun latch(label: String, code: Int) { latchButtons[code] = key(label) { if (!latched.remove(code)) latched.add(code); paintLatches() } }
        plain("Esc", Keys.ESC); plain("Tab", Keys.TAB)
        latch("Ctrl", Keys.LEFTCTRL); latch("Alt", Keys.LEFTALT); latch("Super", Keys.LEFTMETA); latch("Shift", Keys.LEFTSHIFT)
        if (fkeys) for (i in 0 until 12) plain("F${i + 1}", Keys.F[i])
        else { plain("←", Keys.LEFT); plain("↓", Keys.DOWN); plain("↑", Keys.UP); plain("→", Keys.RIGHT) }
        key(if (fkeys) "Arrows" else "F1–12") { fkeys = !fkeys; buildKeys() }
        plain("Home", Keys.HOME); plain("End", Keys.END); plain("PgUp", Keys.PAGEUP); plain("PgDn", Keys.PAGEDOWN); plain("Del", Keys.DELETE)
        paintLatches()
    }

    private fun paintLatches() {
        for ((code, v) in latchButtons) {
            val on = code in latched
            v.background = look.round(if (on) look.accent else if (showScreen) 0xFF2A2E35.toInt() else look.bg, 8f)
            v.setTextColor(if (on) look.onAccent else if (showScreen) Color.WHITE else look.ink)
        }
    }

    /** A key with whatever modifiers are latched; they apply to one key, then let go. */
    private fun pressWithLatched(code: Int) {
        remote.tap(code, latched.toList())
        if (latched.isNotEmpty()) { latched.clear(); paintLatches() }
    }

    override fun toggleKeyboard() {
        val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
        keyboardShown = !keyboardShown
        keysBar.visibility = if (keyboardShown) View.VISIBLE else View.GONE
        input.requestFocus()
        if (keyboardShown) imm.showSoftInput(input, 0) else imm.hideSoftInputFromWindow(input.windowToken, 0)
    }

    // ---- Gestures.Output ----

    override fun moveBy(dx: Float, dy: Float) = remote.move(dx, dy)
    override fun moveTo(x: Float, y: Float) { toVideo(x, y)?.let { remote.abs(it.first, it.second) } }
    override fun buttons(mask: Int) = remote.buttons(mask)
    override fun scroll(dx: Int, dy: Int) = remote.scroll(dx, dy)
    override fun feedback() { input.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS) }

    private fun toVideo(x: Float, y: Float): Pair<Float, Float>? {
        if (videoRect.width() <= 1f || videoRect.height() <= 1f) return null
        return Pair(((x - videoRect.left) / videoRect.width()).coerceIn(0f, 1f), ((y - videoRect.top) / videoRect.height()).coerceIn(0f, 1f))
    }

    // ---- keys from hardware and the soft keyboard ----

    private fun remap(code: Int): Int = when {
        code == Keys.RIGHTALT && Hub.prefs.getBoolean("ralt_super", false) -> Keys.LEFTMETA
        code == Keys.RIGHTSHIFT && Hub.prefs.getBoolean("rshift_esc", false) -> Keys.ESC
        else -> code
    }

    override fun dispatchKeyEvent(e: KeyEvent): Boolean {
        when (e.keyCode) {
            KeyEvent.KEYCODE_VOLUME_UP, KeyEvent.KEYCODE_VOLUME_DOWN, KeyEvent.KEYCODE_VOLUME_MUTE, KeyEvent.KEYCODE_POWER -> return super.dispatchKeyEvent(e)
            KeyEvent.KEYCODE_BACK -> {
                // Some keyboards' Esc arrives as Back; a real Back gesture has no scan code.
                if (e.scanCode != Keys.ESC || e.isFromSource(InputDevice.SOURCE_MOUSE)) return super.dispatchKeyEvent(e)
                if (e.action == KeyEvent.ACTION_DOWN) remote.key(Keys.ESC, true) else if (e.action == KeyEvent.ACTION_UP) remote.key(Keys.ESC, false)
                return true
            }
        }
        val code = remap(Keys.evdev(e))
        if (code == 0) {
            // A character with no key of its own (from a soft keyboard): type it.
            if (e.action == KeyEvent.ACTION_DOWN) e.unicodeChar.takeIf { it > 0 }?.let { typed(String(Character.toChars(it))) }
            return true
        }
        when (e.action) {
            KeyEvent.ACTION_DOWN -> if (latched.isNotEmpty()) pressWithLatched(code) else remote.key(code, true)
            KeyEvent.ACTION_UP -> remote.key(code, false)
        }
        return true
    }

    /** Text from the soft keyboard. With a modifier latched, a character becomes a key combination. */
    fun typed(s: String) {
        if (latched.isNotEmpty() && s.length == 1) {
            val k = Keys.ofChar(s[0])
            if (k != null) {
                val mods = latched.toMutableList()
                if (k.second && Keys.LEFTSHIFT !in mods) mods += Keys.LEFTSHIFT
                remote.tap(k.first, mods)
                latched.clear(); paintLatches()
                return
            }
        }
        // Enter and Tab are keys, not text.
        val buf = StringBuilder()
        for (ch in s) when (ch) {
            '\n' -> { remote.text(buf.toString()); buf.setLength(0); remote.tap(Keys.ENTER) }
            '\t' -> { remote.text(buf.toString()); buf.setLength(0); remote.tap(Keys.TAB) }
            else -> buf.append(ch)
        }
        remote.text(buf.toString())
    }

    // ---- the desktop's screen ----

    private fun startScreen() {
        val sv = surface ?: return
        if (starting || streaming) return
        if (Hub.peers.firstOrNull { it.id == peer }?.up != true) return
        starting = true
        status.text = "Asking for the screen…"
        val dm = resources.displayMetrics
        val maxSide = min(1920, max(dm.widthPixels, dm.heightPixels))
        Hub.viewer = { p, head, blob -> if (p == peer) onVideo(head, blob) }
        Hub.io.execute {
            val req = jo("t" to "screen.start", "max" to maxSide, "fps" to 30, "codecs" to JSONArray(listOf("avc")))
            output?.let { req.put("output", it) }
            val r = Hub.request(peer, req, null, 60_000)
            runOnUiThread {
                starting = false
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (r == null) { status.text = "The desktop did not answer"; return@runOnUiThread }
                if (r.err != null) { status.text = r.detail.ifEmpty { "The desktop refused" }; return@runOnUiThread }
                val outs = r.head.optJSONArray("outputs")
                outputs = if (outs != null) (0 until outs.length()).map { outs.getString(it) } else emptyList()
                if (output == null) output = r.head.optString("output", "").ifEmpty { null }
                videoW = r.head.optInt("w"); videoH = r.head.optInt("h")
                if (videoW <= 0 || videoH <= 0 || !sv.holder.surface.isValid) { status.text = "The desktop sent no picture size"; return@runOnUiThread }
                layoutVideo()
                try { openCodec(sv) } catch (e: Exception) { status.text = "This phone cannot decode the picture: ${e.message}"; return@runOnUiThread }
                streaming = true
                onPeers()
            }
        }
    }

    private fun openCodec(sv: SurfaceView) {
        closeCodec()
        freeInputs.clear()
        waitingKey = true
        val t = HandlerThread("dragline-decode").apply { start() }
        codecThread = t
        val fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, videoW, videoH)
        fmt.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, max(1 shl 20, videoW * videoH))
        if (Build.VERSION.SDK_INT >= 30) fmt.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
        fmt.setInteger(MediaFormat.KEY_PRIORITY, 0)
        val c = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        c.setCallback(object : MediaCodec.Callback() {
            override fun onInputBufferAvailable(mc: MediaCodec, index: Int) { freeInputs.offer(index) }
            override fun onOutputBufferAvailable(mc: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
                try { mc.releaseOutputBuffer(index, true) } catch (e: Exception) {}
            }
            override fun onError(mc: MediaCodec, e: MediaCodec.CodecException) {
                Log.w(Hub.TAG, "decoder: $e")
                waitingKey = true
                if (!e.isRecoverable && !e.isTransient) runOnUiThread { if (streaming) try { openCodec(sv) } catch (x: Exception) {} }
            }
            override fun onOutputFormatChanged(mc: MediaCodec, format: MediaFormat) {
                val w = format.getInteger(MediaFormat.KEY_WIDTH); val h = format.getInteger(MediaFormat.KEY_HEIGHT)
                val cw = if (format.containsKey("crop-right")) format.getInteger("crop-right") - format.getInteger("crop-left") + 1 else w
                val ch = if (format.containsKey("crop-bottom")) format.getInteger("crop-bottom") - format.getInteger("crop-top") + 1 else h
                if (cw != videoW || ch != videoH) { videoW = cw; videoH = ch; runOnUiThread { layoutVideo() } }
            }
        }, Handler(t.looper))
        c.configure(fmt, sv.holder.surface, null, 0)
        c.start()
        codec = c
        askKey()
    }

    private fun closeCodec() {
        val c = codec; codec = null
        try { c?.stop() } catch (e: Exception) {}
        try { c?.release() } catch (e: Exception) {}
        codecThread?.quitSafely(); codecThread = null
        freeInputs.clear()
    }

    private fun stopScreen(tell: Boolean) {
        if (Hub.viewer != null && showScreen) Hub.viewer = null
        if (streaming && tell) Hub.send(peer, jo("t" to "screen.stop"), null, Core.RELIABLE, 30)
        streaming = false
        closeCodec()
    }

    private fun askKey() {
        val now = SystemClock.elapsedRealtime()
        if (now - lastKeyAsk < 700) return
        lastKeyAsk = now
        Hub.send(peer, jo("t" to "screen.key"), null, Core.FAST)
    }

    /** Called on the core's delivery thread for every frame. */
    private fun onVideo(head: JSONObject, blob: ByteArray?) {
        if (head.optString("t") == "screen.info") {
            if (head.optBoolean("stopped")) runOnUiThread { streaming = false; closeCodec(); status.text = "The desktop stopped sharing its screen" }
            else { videoW = head.optInt("w", videoW); videoH = head.optInt("h", videoH); waitingKey = true; runOnUiThread { layoutVideo() } }
            return
        }
        val c = codec ?: return
        if (blob == null || blob.isEmpty()) return
        val key = head.optBoolean("k")
        if (waitingKey && !key) { askKey(); return }
        try {
            val idx = freeInputs.poll(30, TimeUnit.MILLISECONDS)
            if (idx == null) { waitingKey = true; askKey(); return } // decoder is behind: skip ahead to the next keyframe
            val buf = c.getInputBuffer(idx)
            if (buf == null || buf.capacity() < blob.size) { c.queueInputBuffer(idx, 0, 0, 0, 0); waitingKey = true; askKey(); return }
            buf.clear(); buf.put(blob)
            c.queueInputBuffer(idx, 0, blob.size, head.optLong("ts"), 0)
            if (key) waitingKey = false
        } catch (e: Exception) {
            waitingKey = true
        }
    }

    private fun layoutVideo() {
        val sv = surface ?: return
        if (videoW <= 0 || videoH <= 0 || root.width == 0) return
        val availW = root.width - root.paddingLeft - root.paddingRight
        val availH = root.height - root.paddingTop - root.paddingBottom - (if (keysBar.visibility == View.VISIBLE) keysBar.height else 0)
        val scale = min(availW.toFloat() / videoW, availH.toFloat() / videoH)
        val w = (videoW * scale).roundToInt(); val h = (videoH * scale).roundToInt()
        val lp = sv.layoutParams as FrameLayout.LayoutParams
        val top = root.paddingTop + (availH - h) / 2
        if (lp.width != w || lp.height != h || lp.topMargin != top - root.paddingTop) {
            lp.width = w; lp.height = h; lp.gravity = Gravity.TOP or Gravity.CENTER_HORIZONTAL; lp.topMargin = top - root.paddingTop
            sv.layoutParams = lp
        }
        val left = root.paddingLeft + (availW - w) / 2f
        videoRect.set(left, top.toFloat(), left + w, top.toFloat() + h)
    }

    // ---- the surface that takes touches, mice, pens and the soft keyboard ----

    inner class InputView(ctx: Context) : View(ctx) {
        private val ids = IntArray(10); private val xs = FloatArray(10); private val ys = FloatArray(10)
        private val holdTick = Runnable { gestures.tick(SystemClock.uptimeMillis()) }
        private var mouseMask = 0
        private var composing = ""
        private val hint = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = look.dim; textSize = look.dp(14).toFloat(); textAlign = Paint.Align.CENTER }

        init { isFocusable = true; isFocusableInTouchMode = true }

        override fun onDraw(canvas: Canvas) {
            if (showScreen) return
            val lines = listOf("One finger moves the pointer · tap to click", "Tap then drag, or hold, to drag", "Two fingers scroll · two-finger tap is right-click", "Three-finger tap opens the keyboard")
            var y = height / 2f - lines.size * hint.textSize
            for (l in lines) { canvas.drawText(l, width / 2f, y, hint); y += hint.textSize * 1.9f }
        }

        override fun onTouchEvent(e: MotionEvent): Boolean {
            val tool = e.getToolType(e.actionIndex)
            if (tool == MotionEvent.TOOL_TYPE_MOUSE || e.isFromSource(InputDevice.SOURCE_MOUSE)) return mouse(e)
            if (tool == MotionEvent.TOOL_TYPE_STYLUS || tool == MotionEvent.TOOL_TYPE_ERASER) return stylus(e)
            val n = min(e.pointerCount, 10)
            for (i in 0 until n) { ids[i] = e.getPointerId(i); xs[i] = e.getX(i); ys[i] = e.getY(i) }
            val act = when (e.actionMasked) {
                MotionEvent.ACTION_DOWN -> Gestures.Action.DOWN
                MotionEvent.ACTION_POINTER_DOWN -> Gestures.Action.POINTER_DOWN
                MotionEvent.ACTION_MOVE -> Gestures.Action.MOVE
                MotionEvent.ACTION_POINTER_UP -> Gestures.Action.POINTER_UP
                MotionEvent.ACTION_UP -> Gestures.Action.UP
                MotionEvent.ACTION_CANCEL -> Gestures.Action.CANCEL
                else -> return true
            }
            if (act == Gestures.Action.DOWN) requestFocus()
            gestures.touch(act, n, ids, xs, ys, e.getPointerId(e.actionIndex), e.eventTime)
            removeCallbacks(holdTick)
            val due = gestures.holdDeadline
            if (due > 0) postDelayed(holdTick, max(0L, due - SystemClock.uptimeMillis()))
            return true
        }

        private fun buttonsOf(bs: Int): Int {
            var m = 0
            if (bs and MotionEvent.BUTTON_PRIMARY != 0) m = m or BUTTON_LEFT
            if (bs and MotionEvent.BUTTON_SECONDARY != 0) m = m or BUTTON_RIGHT
            if (bs and MotionEvent.BUTTON_TERTIARY != 0) m = m or BUTTON_MIDDLE
            return m
        }

        private var lastMouseX = Float.NaN; private var lastMouseY = Float.NaN

        /** A mouse points at the picture when there is one; otherwise it moves the desktop's pointer by the same distance. */
        private fun mouseMove(e: MotionEvent) {
            if (showScreen) { moveTo(e.x, e.y); return }
            if (!lastMouseX.isNaN()) remote.move(e.x - lastMouseX, e.y - lastMouseY)
            lastMouseX = e.x; lastMouseY = e.y
        }

        private fun mouse(e: MotionEvent): Boolean {
            mouseMove(e)
            var m = buttonsOf(e.buttonState)
            // Some mice report a plain touch with no button state for the main button.
            if (e.buttonState == 0 && (e.actionMasked == MotionEvent.ACTION_DOWN || e.actionMasked == MotionEvent.ACTION_MOVE)) m = BUTTON_LEFT
            if (e.actionMasked == MotionEvent.ACTION_UP || e.actionMasked == MotionEvent.ACTION_CANCEL) m = 0
            if (m != mouseMask) { mouseMask = m; remote.buttons(m) }
            return true
        }

        private fun stylus(e: MotionEvent): Boolean {
            if (showScreen) moveTo(e.x, e.y) else mouseMove(e)
            val side = e.buttonState and (MotionEvent.BUTTON_STYLUS_PRIMARY or MotionEvent.BUTTON_SECONDARY) != 0
            val m = when (e.actionMasked) {
                MotionEvent.ACTION_DOWN, MotionEvent.ACTION_MOVE -> if (side) BUTTON_RIGHT else BUTTON_LEFT
                else -> { lastMouseX = Float.NaN; 0 }
            }
            if (m != mouseMask) { mouseMask = m; remote.buttons(m) }
            return true
        }

        override fun onGenericMotionEvent(e: MotionEvent): Boolean {
            if (!e.isFromSource(InputDevice.SOURCE_CLASS_POINTER)) return super.onGenericMotionEvent(e)
            when (e.actionMasked) {
                MotionEvent.ACTION_HOVER_MOVE, MotionEvent.ACTION_HOVER_ENTER, MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE -> {
                    if (e.actionMasked == MotionEvent.ACTION_HOVER_ENTER) lastMouseX = Float.NaN
                    mouseMove(e)
                    val m = buttonsOf(e.buttonState)
                    if (m != mouseMask) { mouseMask = m; remote.buttons(m) }
                    return true
                }
                MotionEvent.ACTION_HOVER_EXIT -> { lastMouseX = Float.NaN; return true }
                MotionEvent.ACTION_SCROLL -> {
                    val v = e.getAxisValue(MotionEvent.AXIS_VSCROLL); val h = e.getAxisValue(MotionEvent.AXIS_HSCROLL)
                    val vs = if (v == 0f) 0 else -(if (abs(v) < 1f) Math.signum(v).toInt() else v.roundToInt())
                    val hs = if (h == 0f) 0 else (if (abs(h) < 1f) Math.signum(h).toInt() else h.roundToInt())
                    if (vs != 0 || hs != 0) remote.scroll(hs, vs)
                    return true
                }
            }
            return super.onGenericMotionEvent(e)
        }

        override fun onCheckIsTextEditor() = true

        override fun onCreateInputConnection(out: EditorInfo): InputConnection {
            // "Visible password" makes keyboards send letters as they are typed, with no suggestions or composing.
            out.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            out.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_FULLSCREEN or EditorInfo.IME_ACTION_NONE
            composing = ""
            return object : BaseInputConnection(this, false) {
                override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
                    replaceComposing(""); typed(text?.toString() ?: ""); return true
                }
                // A keyboard that composes anyway: type the difference so the desktop always shows what the phone shows.
                override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean { replaceComposing(text?.toString() ?: ""); return true }
                override fun finishComposingText(): Boolean { composing = ""; return true }
                override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                    repeat(beforeLength.coerceAtMost(64)) { remote.tap(Keys.BACKSPACE) }
                    repeat(afterLength.coerceAtMost(64)) { remote.tap(Keys.DELETE) }
                    return true
                }
                override fun sendKeyEvent(event: KeyEvent): Boolean = this@RemoteActivity.dispatchKeyEvent(event)
            }
        }

        private fun replaceComposing(next: String) {
            val common = composing.commonPrefixWith(next).length
            repeat(composing.length - common) { remote.tap(Keys.BACKSPACE) }
            if (next.length > common) typed(next.substring(common))
            composing = next
        }
    }
}
