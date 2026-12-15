package com.twc.dragline

import android.content.Context
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Log
import com.twc.dragline.core.Core
import com.twc.dragline.core.Reply
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CopyOnWriteArraySet
import java.util.concurrent.Executors

fun jo(vararg p: Pair<String, Any?>): JSONObject = JSONObject().apply { for ((k, v) in p) put(k, v ?: JSONObject.NULL) }

class PeerState(val id: String, val name: String, val up: Boolean, val rung: String?, val rtt: Int?, val label: String)

/**
 * The app's one shared state: the core, the paired devices, and the routing of every
 * incoming message to the feature that handles it.
 */
object Hub : Core.Callback {
    const val TAG = "dragline"
    lateinit var app: Context
        private set
    val main = Handler(Looper.getMainLooper())
    val io = Executors.newCachedThreadPool()
    @Volatile var started = false
        private set

    @Volatile var peers: List<PeerState> = emptyList()
        private set
    /** What each desktop said about itself in `info`. */
    val peerInfo = ConcurrentHashMap<String, JSONObject>()

    /** UI refresh hooks; called on the main thread with a topic ("peers", "xfer", "perms"). */
    val listeners = CopyOnWriteArraySet<(String, JSONObject?) -> Unit>()
    /** The screen viewer, when open: gets `v` and `screen.info` straight from the native thread. */
    @Volatile var viewer: ((peer: String, head: JSONObject, blob: ByteArray?) -> Unit)? = null

    /** Open terminal screens: get `term.out` and `term.end` on the native thread, in order. */
    val terminals = CopyOnWriteArraySet<(peer: String, head: JSONObject, blob: ByteArray?) -> Unit>()

    val prefs get() = app.getSharedPreferences("dragline", Context.MODE_PRIVATE)
    var paused: Boolean
        get() = prefs.getBoolean("paused", false)
        set(v) { prefs.edit().putBoolean("paused", v).commit() }

    val deviceName: String
        get() = prefs.getString("name", null)
            ?: (try { Settings.Global.getString(app.contentResolver, "device_name") } catch (e: Exception) { null })
            ?: Build.MODEL ?: "Phone"

    fun init(ctx: Context) { if (!::app.isInitialized) app = ctx.applicationContext }

    @Synchronized
    fun start(ctx: Context): Boolean {
        init(ctx)
        if (started) return true
        if (paused) return false
        started = try { Core.start(app.filesDir.resolve("core").absolutePath, deviceName, this) } catch (e: Throwable) {
            Log.e(TAG, "core failed to start", e); false
        }
        if (started) {
            Files.applyRoots()
            refreshPeers()
        }
        return started
    }

    fun call(vararg p: Pair<String, Any?>): JSONObject =
        if (!started) jo("err" to "Dragline is paused") else try { JSONObject(Core.call(jo(*p).toString())) } catch (e: Throwable) { jo("err" to e.toString()) }

    fun refreshPeers() {
        val arr = call("op" to "peers").optJSONArray("peers") ?: JSONArray()
        val out = ArrayList<PeerState>()
        for (i in 0 until arr.length()) {
            val p = arr.getJSONObject(i)
            val link = p.optJSONObject("link")
            out += PeerState(p.getString("id"), p.optString("name"), p.optBoolean("up"), link?.optString("rung"),
                if (link != null && !link.isNull("rtt_ms")) link.optInt("rtt_ms") else null, link?.optString("label") ?: "")
        }
        peers = out
        notifyUi("peers")
    }

    fun notifyUi(topic: String, data: JSONObject? = null) { main.post { for (l in listeners) l(topic, data) } }

    fun upPeers(): List<PeerState> = peers.filter { it.up }

    /** This phone's switch for one feature and one desktop. Missing means on. */
    fun allowed(peer: String, key: String): Boolean {
        val a = call("op" to "peer", "peer" to peer).optJSONObject("allow") ?: return true
        return a.optBoolean(key, true)
    }

    /** This phone's switch for doing something towards one desktop. Missing means on. */
    fun sending(peer: String, key: String): Boolean {
        val a = call("op" to "peer", "peer" to peer).optJSONObject("send") ?: return true
        return a.optBoolean(key, true)
    }

    /** The desktop's half of "phone → computer", as it last told us. Unknown means on. */
    fun remoteAllows(peer: String, key: String): Boolean = peerInfo[peer]?.optJSONObject("allow")?.optBoolean(key, key != "terminal") ?: (key != "terminal")

    /** The desktop's half of "computer → phone". Unknown means on, except notifications, which start off there. */
    fun remoteSends(peer: String, key: String): Boolean = peerInfo[peer]?.optJSONObject("send")?.optBoolean(key, key != "notifications") ?: (key != "notifications")

    val SEND_KEYS = listOf("clipboard", "notifications", "files", "screen", "input", "open", "terminal")
    val ALLOW_KEYS = listOf("clipboard", "notifications", "files", "screen", "control", "open", "sms", "calls", "contacts", "contactedit", "ring")

    fun send(peer: String, head: JSONObject, blob: ByteArray? = null, cls: Int = Core.RELIABLE, ttl: Int = 0): Int =
        if (!started) 1 else try { Core.send(peer, cls, ttl, head.toString(), blob) } catch (e: Throwable) { 3 }

    /** To every connected desktop that has not switched `feature` off. */
    fun sendAll(feature: String?, head: JSONObject, blob: ByteArray? = null, ttl: Int = 0) {
        for (p in upPeers()) if (feature == null || allowed(p.id, feature)) send(p.id, head, blob, Core.RELIABLE, ttl)
    }

    /** To every connected desktop this phone pushes `feature` to. */
    fun sendAllSending(feature: String, head: JSONObject, blob: ByteArray? = null, ttl: Int = 0) {
        for (p in upPeers()) if (sending(p.id, feature)) send(p.id, head, blob, Core.RELIABLE, ttl)
    }

    /** Blocks. Null on timeout or disconnect. */
    fun request(peer: String, head: JSONObject, blob: ByteArray? = null, timeoutMs: Int = 15000, bulk: Boolean = false): Reply? =
        if (!started) null else Reply.decode(Core.request(peer, head.toString(), blob, timeoutMs, bulk))

    fun reply(peer: String, req: JSONObject, extra: JSONObject? = null, blob: ByteArray? = null, bulk: Boolean = false) {
        val h = extra ?: JSONObject()
        h.put("t", req.optString("t") + ".ok")
        if (req.has("id")) h.put("re", req.get("id"))
        // Bulk blocks until the data is on its way, so it gets a thread of its own.
        if (bulk) io.execute { send(peer, h, blob, Core.BULK) }
        else send(peer, h, blob, Core.RELIABLE, 60)
    }

    fun replyErr(peer: String, req: JSONObject, err: String, detail: String) {
        if (!req.has("id")) return
        send(peer, jo("t" to req.optString("t") + ".err", "re" to req.get("id"), "err" to err, "detail" to detail), null, Core.RELIABLE, 60)
    }

    /** Checks the switch and the Android permission; answers the request itself when refused. */
    fun gate(peer: String, req: JSONObject, feature: String, granted: Boolean, what: String): Boolean {
        if (!allowed(peer, feature)) { replyErr(peer, req, "denied", "$what is switched off on the phone"); return false }
        if (!granted) { replyErr(peer, req, "permission", "Dragline on the phone has not been given permission for ${what.lowercase()}"); return false }
        return true
    }

    // ---- Core.Callback ----

    override fun onMessage(peer: String, head: String, blob: ByteArray?) {
        val h = try { JSONObject(head) } catch (e: Exception) { return }
        val t = h.optString("t")
        if (t == "v" || t == "screen.info") { viewer?.invoke(peer, h, blob); return }
        if (t == "term.out" || t == "term.end") { for (l in terminals) l(peer, h, blob); return }
        if (t == "screen.key") {
            // A viewer still asking for a picture after sharing ended (the phone was
            // locked, Android withdrew the capture) has to be told, or it waits forever.
            if (!Cast.wantKey(peer)) send(peer, jo("t" to "screen.info", "stopped" to true), null, Core.RELIABLE, 30)
            return
        }
        io.execute {
            try { route(peer, t, h, blob) } catch (e: Throwable) {
                Log.e(TAG, "handling $t", e)
                replyErr(peer, h, "failed", e.message ?: e.javaClass.simpleName)
            }
        }
    }

    private fun route(peer: String, t: String, h: JSONObject, blob: ByteArray?) {
        when {
            t == "info" -> { peerInfo[peer] = h; notifyUi("peers"); notifyUi("info") }
            t == "clip.set" -> Clip.onRemote(peer, h.optString("text"))
            t == "ring" -> if (allowed(peer, "ring")) Ring.set(h.optBoolean("on"))
            t == "notif.dismiss" || t == "notif.action" || t == "notif.icon" -> NotifService.handle(peer, t, h)
            t == "notif.post" || t == "notif.remove" || t == "notif.sync" -> FromDesktop.notif(peer, t, h)
            t == "share" -> FromDesktop.share(peer, h)
            t.startsWith("sms.") -> Sms.handle(peer, t, h)
            t.startsWith("contacts.") -> People.handle(peer, t, h)
            t.startsWith("call.") -> Calls.handle(peer, t, h)
            t.startsWith("pin.") -> ControlService.handle(peer, t, h)
            t == "screen.start" -> Cast.onStart(peer, h)
            t == "screen.stop" -> Cast.stop(peer, false)
            t.endsWith(".ok") || t.endsWith(".err") -> {}
            else -> if (h.has("id")) replyErr(peer, h, "unsupported", "This phone's Dragline does not know \"$t\"")
        }
    }

    override fun onEvent(json: String) {
        val e = try { JSONObject(json) } catch (x: Exception) { return }
        val peer = e.optString("peer")
        when (e.optString("ev")) {
            "up" -> io.execute {
                refreshPeers()
                sendInfo(peer)
                NotifService.syncTo(peer)
                Calls.sendState(peer)
                ConnectionService.refresh()
            }
            "down" -> { refreshPeers(); Cast.onPeerDown(peer); ConnectionService.refresh() }
            "link", "paired" -> { refreshPeers(); ConnectionService.refresh() }
            "unpaired" -> { peerInfo.remove(peer); FromDesktop.clear(peer); refreshPeers(); ConnectionService.refresh() }
            "xfer" -> { Files.onXfer(e); notifyUi("xfer", e) }
        }
    }

    fun sendInfo(peer: String? = null) {
        val b = Battery.read(app)
        for (id in if (peer != null) listOf(peer) else upPeers().map { it.id }) {
            // The switches are per desktop, so each one gets its own copy.
            val rec = call("op" to "peer", "peer" to id)
            val allow = JSONObject(); val sendMap = JSONObject()
            for (k in ALLOW_KEYS) allow.put(k, rec.optJSONObject("allow")?.optBoolean(k, true) ?: true)
            for (k in SEND_KEYS) sendMap.put(k, rec.optJSONObject("send")?.optBoolean(k, true) ?: true)
            send(id, jo(
                "t" to "info", "name" to deviceName, "kind" to "phone", "version" to BuildConfig.VERSION_NAME, "build" to BuildConfig.BUILD,
                "os" to "Android ${Build.VERSION.RELEASE}", "model" to "${Build.MANUFACTURER} ${Build.MODEL}",
                "features" to JSONArray(listOf("clipboard", "notifications", "sms", "calls", "contacts", "contactedit", "files", "screen", "control", "ring", "open", "vp8")),
                "battery" to b.first, "charging" to b.second, "sims" to Sms.sims(), "perms" to Perms.map(app),
                "allow" to allow, "send" to sendMap
            ))
        }
    }
}
