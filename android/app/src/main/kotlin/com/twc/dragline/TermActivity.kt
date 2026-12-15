package com.twc.dragline

import android.annotation.SuppressLint
import android.app.Activity
import android.app.AlertDialog
import android.content.ClipboardManager
import android.graphics.Color
import android.os.Bundle
import android.util.Base64
import android.view.View
import android.view.WindowManager
import android.webkit.JavascriptInterface
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.TextView
import org.json.JSONArray
import org.json.JSONObject

/**
 * A terminal on one desktop: a shell there, drawn here. The desktop only opens one if
 * its owner switched the terminal on for this phone.
 *
 * The screen itself is xterm.js in a web view (assets/term); this class carries bytes
 * between it and the desktop. The on-screen keyboard types through [TermView] instead of
 * the page. Keys and output travel on the reliable lane, so a network
 * change in the middle of a command loses nothing: it catches up when the link is back.
 */
class TermActivity : Activity() {
    private lateinit var look: Look
    private lateinit var peer: String
    private lateinit var web: TermView
    private lateinit var status: TextView
    private lateinit var ctrl: TextView
    private lateinit var alt: TextView
    /** The desktop's number for this terminal; 0 until it has opened one, -1 once it is over. */
    @Volatile private var term = 0L
    private var ctrlOn = false
    private var altOn = false

    private val keep = object : Runnable {
        override fun run() {
            // Tells the desktop this terminal is still wanted, so it is not tidied away.
            if (term > 0) Hub.io.execute { Hub.send(peer, jo("t" to "term.keep", "terms" to JSONArray(listOf(term))), null, ttl = 60) }
            Hub.main.postDelayed(this, 30_000)
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Hub.init(this)
        look = Look(this)
        peer = intent.getStringExtra("peer") ?: run { finish(); return }
        val bg = 0xFF0E1116.toInt()
        window.statusBarColor = bg; window.navigationBarColor = bg
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)

        val root = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setBackgroundColor(bg) }
        root.setOnApplyWindowInsetsListener { v, insets ->
            @Suppress("DEPRECATION")
            v.setPadding(insets.systemWindowInsetLeft, insets.systemWindowInsetTop, insets.systemWindowInsetRight, insets.systemWindowInsetBottom)
            insets
        }
        val ink = 0xFFE9ECF1.toInt(); val dim = 0xFF98A1AE.toInt()
        val head = look.row().apply { setPadding(look.dp(14), look.dp(8), look.dp(8), look.dp(6)) }
        status = look.text("Opening a terminal…", 13f, dim)
        head.add(status, 0, WRAP, 1f)
        head.add(barKey("A−", dim) { js("zoom(-1)") }, WRAP)
        head.add(barKey("A+", dim) { js("zoom(1)") }, WRAP, left = 4)
        head.add(barKey("Close", ink) { askClose() }, WRAP, left = 4)
        root.add(head)

        web = TermView(this).apply {
            setBackgroundColor(bg)
            settings.javaScriptEnabled = true
            settings.allowContentAccess = false
            // Only the bundled page is ever shown; nothing it is sent can take it elsewhere.
            webViewClient = object : WebViewClient() {
                override fun shouldOverrideUrlLoading(view: WebView, request: android.webkit.WebResourceRequest) = true
            }
            addJavascriptInterface(Bridge(), "Android")
            onTyped = { text -> js("typed('${Base64.encodeToString(text.toByteArray(), Base64.NO_WRAP)}')") }
            armed = { ctrlOn || altOn }
            overScrollMode = View.OVER_SCROLL_NEVER
        }
        root.add(web, FILL, 0, 1f)

        // Keys a phone keyboard does not have.
        val keys = look.row().apply { setPadding(look.dp(6), look.dp(4), look.dp(6), look.dp(6)) }
        fun k(label: String, name: String) = keys.add(barKey(label, ink) { web.forget(); js("key(${JSONObject.quote(name)})") }, WRAP, left = 4)
        k("Esc", "esc"); k("Tab", "tab")
        ctrl = barKey("Ctrl", ink) { ctrlOn = !ctrlOn; showMods(); js("mod('ctrl', $ctrlOn)") }
        alt = barKey("Alt", ink) { altOn = !altOn; showMods(); js("mod('alt', $altOn)") }
        keys.add(ctrl, WRAP, left = 4); keys.add(alt, WRAP, left = 4)
        k("←", "left"); k("↓", "down"); k("↑", "up"); k("→", "right")
        for (c in listOf("/", "-", "|", "~", "_", "\\", "$", "&", "*", "<", ">", "'", "\"", "`")) k(c, c)
        k("Home", "home"); k("End", "end"); k("PgUp", "pgup"); k("PgDn", "pgdn")
        keys.add(barKey("Paste", ink) {
            val clip = (getSystemService(CLIPBOARD_SERVICE) as ClipboardManager).primaryClip
            val text = clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(this)?.toString().orEmpty()
            web.forget()
            if (text.isNotEmpty()) js("paste('${Base64.encodeToString(text.toByteArray(), Base64.NO_WRAP)}')")
        }, WRAP, left = 4)
        root.add(HorizontalScrollView(this).apply { isHorizontalScrollBarEnabled = false; addView(keys) })

        setContentView(root)
        web.loadUrl("file:///android_asset/term/index.html")
    }

    private fun barKey(label: String, color: Int, onClick: () -> Unit): TextView = look.text(label, 14f, color, true).apply {
        gravity = android.view.Gravity.CENTER
        background = look.round(0xFF181C23.toInt(), 8f, 0xFF2A303A.toInt())
        setPadding(look.dp(12), look.dp(8), look.dp(12), look.dp(8)); minWidth = look.dp(40); minHeight = look.dp(40)
        isClickable = true
        setOnClickListener { onClick() }
    }

    private fun showMods() {
        fun paint(v: TextView, on: Boolean) { v.background = look.round(if (on) 0xFF7CC4A4.toInt() else 0xFF181C23.toInt(), 8f, 0xFF2A303A.toInt()); v.setTextColor(if (on) 0xFF0B1A14.toInt() else 0xFFE9ECF1.toInt()) }
        paint(ctrl, ctrlOn); paint(alt, altOn)
    }

    private fun js(code: String) { web.evaluateJavascript(code, null) }

    private fun say() {
        val p = Hub.peers.firstOrNull { it.id == peer }
        status.text = when {
            term < 0 -> "Ended"
            p == null -> "Not paired any more"
            term == 0L -> "Opening a terminal on ${p.name}…"
            !p.up -> "${p.name} · reconnecting; what you type is sent when the link is back"
            else -> "${p.name} · ${rungName(p.rung)}"
        }
        status.setTextColor(if (p != null && !p.up && term >= 0) look.warn else 0xFF98A1AE.toInt())
    }

    private fun end(text: String) {
        if (term < 0) return
        term = -1
        js("ended(${JSONObject.quote(text)})")
        say()
    }

    /** Called from the web page, on a thread of its own. */
    private inner class Bridge {
        @JavascriptInterface fun ready(cols: Int, rows: Int) {
            Hub.io.execute {
                val r = Hub.request(peer, jo("t" to "term.open", "cols" to cols, "rows" to rows), timeoutMs = 20_000)
                Hub.main.post {
                    when {
                        isDestroyed -> if (r != null && r.err == null) Hub.send(peer, jo("t" to "term.close", "term" to r.head.optLong("term")), null, ttl = 600)
                        r == null -> end("The computer did not answer. Close this and try again when it is connected.")
                        r.err != null -> end(r.detail)
                        else -> { term = r.head.optLong("term"); say(); size(lastCols, lastRows) }
                    }
                }
            }
        }
        @JavascriptInterface fun input(b64: String) {
            val t = term
            if (t > 0) Hub.send(peer, jo("t" to "term.in", "term" to t), Base64.decode(b64, Base64.DEFAULT))
        }
        @JavascriptInterface fun size(cols: Int, rows: Int) {
            lastCols = cols; lastRows = rows
            val t = term
            if (t > 0) Hub.send(peer, jo("t" to "term.size", "term" to t, "cols" to cols, "rows" to rows))
        }
        @JavascriptInterface fun ack(n: Double) {
            val t = term
            if (t > 0) Hub.send(peer, jo("t" to "term.ack", "term" to t, "n" to n.toLong()), null, ttl = 60)
        }
        @JavascriptInterface fun mods(c: Boolean, a: Boolean) { Hub.main.post { ctrlOn = c; altOn = a; showMods() } }
    }
    @Volatile private var lastCols = 80
    @Volatile private var lastRows = 24
    private fun size(cols: Int, rows: Int) { Hub.send(peer, jo("t" to "term.size", "term" to term, "cols" to cols, "rows" to rows)) }

    // Output arrives on the core's thread, in order; the main thread keeps that order.
    private val onTerm: (String, JSONObject, ByteArray?) -> Unit = { from, h, blob ->
        if (from == peer) Hub.main.post {
            if (h.optLong("term") == term && term > 0) when (h.optString("t")) {
                "term.out" -> js("out('${Base64.encodeToString(blob ?: ByteArray(0), Base64.NO_WRAP)}', ${h.optLong("n")})")
                "term.end" -> end(h.optString("why").ifEmpty { if (h.isNull("code")) "The shell ended." else "The shell ended (exit code ${h.optInt("code")})." })
            }
        }
    }
    private val uiListener: (String, JSONObject?) -> Unit = { topic, _ -> if (topic == "peers") say() }

    override fun onStart() {
        super.onStart()
        Hub.terminals += onTerm; Hub.listeners += uiListener
        Hub.main.removeCallbacks(keep); Hub.main.postDelayed(keep, 30_000)
        say()
    }

    // Stays subscribed while in the background: a long command keeps printing.
    override fun onDestroy() {
        Hub.terminals -= onTerm; Hub.listeners -= uiListener
        Hub.main.removeCallbacks(keep)
        val t = term
        if (t > 0) Hub.io.execute { Hub.send(peer, jo("t" to "term.close", "term" to t), null, ttl = 600) }
        term = -1
        if (::web.isInitialized) web.destroy()
        super.onDestroy()
    }

    private fun askClose() {
        if (term <= 0) { finish(); return }
        AlertDialog.Builder(this).setMessage("Close this terminal? The shell and anything still running in it on the computer will stop.")
            .setPositiveButton("Close") { _, _ -> finish() }.setNegativeButton("Keep open", null).show()
    }

    @Deprecated("Deprecated in Java")
    override fun onBackPressed() { askClose() }
}
