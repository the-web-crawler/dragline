package com.twc.dragline

import android.app.Notification
import android.app.NotificationManager
import android.app.RemoteInput
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.drawable.Drawable
import android.os.Bundle
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.util.concurrent.ConcurrentHashMap

/** Mirrors this phone's notifications to the desktop and carries its dismissals, taps and replies back. */
class NotifService : NotificationListenerService() {
    companion object {
        @Volatile var instance: NotifService? = null
        /** What we last sent for each key, so a notification that reposts itself unchanged is not resent. */
        private val sent = ConcurrentHashMap<String, Int>()

        fun blocked(): Set<String> = Hub.prefs.getStringSet("notif_blocked", emptySet()) ?: emptySet()

        fun syncTo(peer: String) { instance?.sync(peer) }

        fun handle(peer: String, t: String, h: JSONObject) {
            val s = instance
            // Acting on this phone's notifications belongs to the phone → computer direction.
            if (!Hub.sending(peer, "notifications")) { Hub.replyErr(peer, h, "denied", "Notifications to the computer are switched off on the phone"); return }
            if (s == null) { Hub.replyErr(peer, h, "permission", "Dragline on the phone has not been given permission for notification access"); return }
            when (t) {
                "notif.dismiss" -> try { s.cancelNotification(h.optString("key")) } catch (e: Exception) {}
                "notif.action" -> s.act(peer, h)
                "notif.icon" -> {
                    val png = try { png(s.packageManager.getApplicationIcon(h.optString("pkg")), 96, 64 * 1024) } catch (e: Exception) { null }
                    if (png == null) Hub.replyErr(peer, h, "failed", "No icon for that app") else Hub.reply(peer, h, null, png)
                }
            }
        }

        fun png(d: Drawable?, max: Int, limit: Int): ByteArray? {
            if (d == null) return null
            var size = max
            while (size >= 24) {
                val w = d.intrinsicWidth.takeIf { it > 0 } ?: size
                val h = d.intrinsicHeight.takeIf { it > 0 } ?: size
                val scale = size.toFloat() / maxOf(w, h)
                val bw = maxOf(1, (w * scale).toInt()); val bh = maxOf(1, (h * scale).toInt())
                val bmp = Bitmap.createBitmap(bw, bh, Bitmap.Config.ARGB_8888)
                d.setBounds(0, 0, bw, bh); d.draw(Canvas(bmp))
                val out = ByteArrayOutputStream()
                bmp.compress(Bitmap.CompressFormat.PNG, 100, out)
                bmp.recycle()
                if (out.size() <= limit) return out.toByteArray()
                size = size * 2 / 3
            }
            return null
        }
    }

    override fun onListenerConnected() {
        instance = this
        Hub.init(this)
        ConnectionService.ensure(this)
        Hub.io.execute { for (p in Hub.upPeers()) sync(p.id); Hub.sendInfo() }
    }

    override fun onListenerDisconnected() { instance = null }
    override fun onDestroy() { instance = null; super.onDestroy() }

    private fun wanted(sbn: StatusBarNotification): Boolean {
        val n = sbn.notification
        if (sbn.packageName == packageName) return false
        if (n.flags and Notification.FLAG_GROUP_SUMMARY != 0) return false
        if (sbn.packageName in blocked()) return false
        // Ongoing chatter (music controls, "app is running", downloads) is not worth a desktop popup.
        if (sbn.isOngoing && n.category != Notification.CATEGORY_CALL && n.category != Notification.CATEGORY_ALARM && n.category != Notification.CATEGORY_NAVIGATION) return false
        if (n.category == Notification.CATEGORY_TRANSPORT || n.category == Notification.CATEGORY_SERVICE || n.category == Notification.CATEGORY_PROGRESS) return false
        val ex = n.extras
        return !(ex.getCharSequence(Notification.EXTRA_TITLE).isNullOrBlank() && ex.getCharSequence(Notification.EXTRA_TEXT).isNullOrBlank())
    }

    private fun build(sbn: StatusBarNotification): Pair<JSONObject, ByteArray?> {
        val n = sbn.notification
        val ex: Bundle = n.extras
        val app = try { packageManager.getApplicationLabel(packageManager.getApplicationInfo(sbn.packageName, 0)).toString() } catch (e: Exception) { sbn.packageName }
        val title = ex.getCharSequence(Notification.EXTRA_TITLE)?.toString() ?: ""
        val text = (ex.getCharSequence(Notification.EXTRA_BIG_TEXT) ?: ex.getCharSequence(Notification.EXTRA_TEXT))?.toString() ?: ""
        val actions = JSONArray()
        n.actions?.forEach { a ->
            actions.put(jo("title" to (a.title?.toString() ?: ""), "reply" to (a.remoteInputs?.any { it.allowFreeFormInput } ?: false)))
        }
        val silent = try {
            val r = Ranking(); currentRanking.getRanking(sbn.key, r) && r.importance < NotificationManager.IMPORTANCE_DEFAULT
        } catch (e: Exception) { false }
        val head = jo("t" to "notif.post", "key" to sbn.key, "pkg" to sbn.packageName, "app" to app, "title" to title, "text" to text,
            "time" to (if (n.`when` > 0) n.`when` else sbn.postTime), "silent" to silent, "ongoing" to sbn.isOngoing, "actions" to actions,
            "category" to (n.category ?: ""))
        val icon = try { png(n.getLargeIcon()?.loadDrawable(this), 128, 64 * 1024) } catch (e: Exception) { null }
        return Pair(head, icon)
    }

    private fun post(sbn: StatusBarNotification, only: String? = null) {
        if (!wanted(sbn)) return
        val (head, icon) = build(sbn)
        val sig = (head.optString("title") + "\u0000" + head.optString("text") + "\u0000" + head.optJSONArray("actions")).hashCode()
        if (only == null && sent.put(sbn.key, sig) == sig) return
        if (only != null) { sent[sbn.key] = sig; if (Hub.sending(only, "notifications")) Hub.send(only, head, icon) }
        else Hub.sendAllSending("notifications", head, icon)
    }

    fun sync(peer: String) {
        if (!Hub.sending(peer, "notifications")) {
            // Clears whatever the computer still shows from before the switch went off.
            Hub.send(peer, jo("t" to "notif.sync", "keys" to JSONArray()))
            return
        }
        val active = try { activeNotifications?.filter { wanted(it) } ?: emptyList() } catch (e: Exception) { emptyList() }
        Hub.send(peer, jo("t" to "notif.sync", "keys" to JSONArray(active.map { it.key })))
        for (sbn in active) post(sbn, peer)
    }

    override fun onNotificationPosted(sbn: StatusBarNotification) {
        if (!Hub.started) return
        Hub.io.execute { try { post(sbn) } catch (e: Exception) { Log.w(Hub.TAG, "notif post: $e") } }
    }

    override fun onNotificationRemoved(sbn: StatusBarNotification) {
        if (!Hub.started) return
        if (sent.remove(sbn.key) != null) Hub.io.execute { Hub.sendAllSending("notifications", jo("t" to "notif.remove", "key" to sbn.key)) }
    }

    private fun act(peer: String, h: JSONObject) {
        val key = h.optString("key")
        val sbn = try { activeNotifications?.firstOrNull { it.key == key } } catch (e: Exception) { null }
        val action = sbn?.notification?.actions?.getOrNull(h.optInt("index", -1))
        if (action == null) { Hub.replyErr(peer, h, "failed", "That notification is gone"); return }
        try {
            val intent = Intent()
            val text = h.optString("text", "")
            val inputs = action.remoteInputs
            if (text.isNotEmpty() && inputs != null && inputs.isNotEmpty()) {
                val b = Bundle()
                for (ri in inputs) b.putCharSequence(ri.resultKey, text)
                RemoteInput.addResultsToIntent(inputs, intent, b)
            }
            action.actionIntent.send(this, 0, intent)
            if (h.has("id")) Hub.reply(peer, h)
        } catch (e: Exception) {
            Hub.replyErr(peer, h, "failed", e.message ?: "Could not run that action")
        }
    }
}
