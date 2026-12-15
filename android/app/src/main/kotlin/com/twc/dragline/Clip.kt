package com.twc.dragline

import android.app.Activity
import android.app.PendingIntent
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.service.quicksettings.TileService
import android.widget.Toast

/** Clipboard sync. Setting works from the background; reading only works with window focus. */
object Clip {
    @Volatile private var lastRemote: String? = null
    @Volatile private var lastSent: String? = null

    /** When this app last put something on the clipboard itself (elapsedRealtime). */
    @Volatile var selfSetAt = 0L
        private set

    fun onRemote(peer: String, text: String) {
        if (text.isEmpty() || !Hub.allowed(peer, "clipboard")) return
        lastRemote = text
        Hub.main.post { try { setOwn(Hub.app, text) } catch (e: Exception) {} }
    }

    /**
     * Puts text on the clipboard and remembers having done so: Android shows its "copied"
     * preview for this too, and that must not be taken for the user copying something.
     */
    fun setOwn(ctx: Context, text: String) {
        selfSetAt = SystemClock.elapsedRealtime()
        ctx.getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("Dragline", text))
    }

    /** One line in the computer's log about why the clipboard was looked at; never its contents. */
    fun report(line: String) {
        android.util.Log.i("dragline", line)
        for (p in Hub.upPeers()) Hub.send(p.id, jo("t" to "log", "text" to line), null, 0, 60)
    }

    /**
     * Reads the clipboard and sends it if it is new. Must run while one of our windows has
     * focus. Returns a short line saying what happened.
     */
    fun readAndSend(ctx: Context, manual: Boolean): String {
        val cm = ctx.getSystemService(ClipboardManager::class.java)
        val clip = try { cm.primaryClip } catch (e: Exception) { null } ?: return "Clipboard is empty"
        if (clip.itemCount == 0) return "Clipboard is empty"
        val sensitive = clip.description?.extras?.let { it.getBoolean("android.content.extra.IS_SENSITIVE", false) || it.getBoolean("android.content.extra.IS_SENSITIVE".lowercase(), false) } ?: false
        if (sensitive) return "Marked sensitive, not sent"
        val text = clip.getItemAt(0).coerceToText(ctx)?.toString() ?: ""
        if (text.isEmpty()) return "Clipboard has no text"
        if (text.length > 1_000_000) return "Too large to send"
        // Do not bounce back what the desktop just gave us, and do not repeat ourselves.
        if (!manual && (text == lastRemote || text == lastSent)) return "Unchanged"
        val connected = Hub.upPeers()
        if (connected.isEmpty()) return "No desktop connected"
        val up = connected.filter { Hub.sending(it.id, "clipboard") }
        if (up.isEmpty()) return "Sending the clipboard to the computer is switched off"
        lastSent = text
        for (p in up) Hub.send(p.id, jo("t" to "clip.set", "text" to text), null, 0, 60)
        return "Clipboard sent to ${up.joinToString { it.name }}"
    }
}

/** Invisible activity: takes focus for a moment, reads the clipboard, sends it, leaves. */
class ClipActivity : Activity() {
    private var done = false
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        ConnectionService.ensure(this)
    }
    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus || done) return
        done = true
        // Peers may not be loaded yet if the process just started.
        Hub.main.postDelayed({
            val msg = if (!Hub.started) "Dragline is paused" else Clip.readAndSend(this, true)
            Toast.makeText(applicationContext, msg, Toast.LENGTH_SHORT).show()
            finish()
        }, if (Hub.upPeers().isEmpty()) 700 else 50)
    }
}

class ClipTile : TileService() {
    override fun onClick() {
        val i = Intent(this, ClipActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        if (Build.VERSION.SDK_INT >= 34) startActivityAndCollapse(PendingIntent.getActivity(this, 0, i, PendingIntent.FLAG_IMMUTABLE))
        else @Suppress("DEPRECATION") startActivityAndCollapse(i)
    }
}

/** "Send to desktop" in the share sheet: links open there, text lands in its clipboard, files are uploaded. */
class ShareActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        ConnectionService.ensure(this)
        val i = intent
        val uris = ArrayList<Uri>()
        if (i.action == Intent.ACTION_SEND) (i.getParcelableExtra<Uri>(Intent.EXTRA_STREAM))?.let { uris += it }
        if (i.action == Intent.ACTION_SEND_MULTIPLE) i.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM)?.let { uris += it }
        val text = i.getStringExtra(Intent.EXTRA_TEXT)
        Hub.main.postDelayed({
            val open = Hub.peers.filter { Hub.sending(it.id, "open") }
            val peer = open.firstOrNull { it.up } ?: open.firstOrNull()
            val msg = when {
                !Hub.started -> "Dragline is paused"
                Hub.peers.isEmpty() -> "No desktop paired"
                peer == null -> "Sharing to the computer is switched off in Dragline"
                uris.isNotEmpty() -> { Files.uploadUris(this, peer.id, null, uris); "Sending ${uris.size} file${if (uris.size == 1) "" else "s"} to ${peer.name}" }
                !text.isNullOrBlank() -> {
                    val t = text.trim()
                    val isUrl = Regex("^https?://\\S+$").matches(t)
                    Hub.send(peer.id, if (isUrl) jo("t" to "share", "url" to t) else jo("t" to "share", "text" to text), null, 0, 600)
                    if (peer.up) "Sent to ${peer.name}" else "Will be sent when ${peer.name} is back"
                }
                else -> "Nothing to send"
            }
            Toast.makeText(applicationContext, msg, Toast.LENGTH_SHORT).show()
            finish()
        }, if (Hub.peers.isEmpty()) 700 else 0)
    }
}
