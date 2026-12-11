package com.twc.dragline

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.widget.Toast
import org.json.JSONObject
import java.util.concurrent.ConcurrentHashMap

/**
 * The computer → phone side of notifications and links: the computer's own
 * notifications shown here, and links or text it hands over.
 */
object FromDesktop {
    private const val CH_NOTIF = "desktop"
    private const val CH_SHARE = "desktop_share"
    const val ACTION_DISMISSED = "com.twc.dragline.DESK_DISMISSED"
    const val ACTION_COPY = "com.twc.dragline.DESK_COPY"

    /** peer -> the keys we are showing for it. */
    private val shown = ConcurrentHashMap<String, MutableSet<String>>()

    private fun nm(): NotificationManager {
        val nm = Hub.app.getSystemService(NotificationManager::class.java)
        if (nm.getNotificationChannel(CH_NOTIF) == null) {
            nm.createNotificationChannel(NotificationChannel(CH_NOTIF, "From your computer", NotificationManager.IMPORTANCE_DEFAULT))
            nm.createNotificationChannel(NotificationChannel(CH_SHARE, "Links and text from your computer", NotificationManager.IMPORTANCE_HIGH))
        }
        return nm
    }

    private fun tag(peer: String, key: String) = "desk:$peer:$key"
    private fun name(peer: String) = Hub.peers.firstOrNull { it.id == peer }?.name ?: "your computer"
    private fun pi(ctx: Context, action: String, peer: String, key: String, extra: String? = null): PendingIntent {
        val i = Intent(ctx, FromDesktopReceiver::class.java).setAction(action).setData(Uri.parse("dragline://n/${Uri.encode(peer)}/${Uri.encode(key)}"))
            .putExtra("peer", peer).putExtra("key", key)
        if (extra != null) i.putExtra("text", extra)
        return PendingIntent.getBroadcast(ctx, 0, i, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    }

    fun notif(peer: String, t: String, h: JSONObject) {
        val ctx = Hub.app
        if (!Hub.allowed(peer, "notifications")) {
            clear(peer)
            return
        }
        val keys = shown.getOrPut(peer) { ConcurrentHashMap.newKeySet() }
        when (t) {
            "notif.post" -> {
                val key = h.optString("key")
                if (key.isEmpty() || !Perms.postNotifications(ctx)) return
                val app = h.optString("app").ifEmpty { name(peer) }
                val title = h.optString("title"); val text = h.optString("text")
                val b = Notification.Builder(ctx, CH_NOTIF).setSmallIcon(R.drawable.ic_stat)
                    .setSubText(app)
                    .setContentTitle(title.ifEmpty { app })
                    .setContentText(text)
                    .setStyle(Notification.BigTextStyle().bigText(text))
                    .setAutoCancel(true)
                    // Its own group per notification, so Android does not fold it under the connection status.
                    .setGroup("desk:$peer:$key")
                    .setOnlyAlertOnce(keys.contains(key))
                    .setDeleteIntent(pi(ctx, ACTION_DISMISSED, peer, key))
                val time = h.optLong("time", 0)
                if (time > 0) b.setWhen(time).setShowWhen(true)
                keys += key
                try { nm().notify(tag(peer, key), 50, b.build()) } catch (e: Exception) {}
            }
            "notif.remove" -> {
                val key = h.optString("key")
                if (keys.remove(key)) nm().cancel(tag(peer, key), 50)
            }
            "notif.sync" -> {
                // The computer's full list: anything else of its we still show is stale.
                val arr = h.optJSONArray("keys")
                val live = HashSet<String>()
                if (arr != null) for (i in 0 until arr.length()) live += arr.optString(i)
                for (k in keys.toList()) if (k !in live) { keys.remove(k); nm().cancel(tag(peer, k), 50) }
            }
        }
    }

    /** Removes everything shown for one computer (unpaired, or the switch went off). */
    fun clear(peer: String) {
        val keys = shown.remove(peer) ?: return
        val nm = nm()
        for (k in keys) nm.cancel(tag(peer, k), 50)
    }

    /** The user swiped one away here: close it on the computer too. */
    fun dismissed(peer: String, key: String) {
        shown[peer]?.remove(key)
        Hub.io.execute { Hub.send(peer, jo("t" to "notif.dismiss", "key" to key), null, 0, 600) }
    }

    fun share(peer: String, h: JSONObject) {
        val ctx = Hub.app
        if (!Hub.allowed(peer, "open") || !Perms.postNotifications(ctx)) return
        val url = h.optString("url"); val text = h.optString("text")
        val id = (System.nanoTime() and 0x7fffffff).toInt()
        val b = Notification.Builder(ctx, CH_SHARE).setSmallIcon(R.drawable.ic_stat).setAutoCancel(true).setGroup("deskshare:$id")
        if (url.isNotEmpty()) {
            // Only web links are opened; anything else could start an arbitrary app.
            if (!Regex("^https?://\\S+$").matches(url)) return
            val view = Intent(Intent.ACTION_VIEW, Uri.parse(url)).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            b.setContentTitle("Link from ${name(peer)}").setContentText(url).setStyle(Notification.BigTextStyle().bigText(url))
                .setContentIntent(PendingIntent.getActivity(ctx, id, view, PendingIntent.FLAG_IMMUTABLE))
        } else if (text.isNotEmpty()) {
            val shownText = if (text.length > 4000) text.substring(0, 4000) + "…" else text
            b.setContentTitle("Text from ${name(peer)}").setContentText(shownText).setStyle(Notification.BigTextStyle().bigText(shownText))
                .addAction(Notification.Action.Builder(null, "Copy", pi(ctx, ACTION_COPY, peer, "share$id", if (text.length > 100_000) text.substring(0, 100_000) else text)).build())
        } else return
        try { nm().notify("deskshare", id, b.build()) } catch (e: Exception) {}
    }
}

class FromDesktopReceiver : BroadcastReceiver() {
    override fun onReceive(ctx: Context, intent: Intent) {
        Hub.init(ctx)
        val peer = intent.getStringExtra("peer") ?: return
        val key = intent.getStringExtra("key") ?: return
        when (intent.action) {
            FromDesktop.ACTION_DISMISSED -> FromDesktop.dismissed(peer, key)
            FromDesktop.ACTION_COPY -> {
                val text = intent.getStringExtra("text") ?: return
                try {
                    ctx.getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("Dragline", text))
                    Toast.makeText(ctx.applicationContext, "Copied", Toast.LENGTH_SHORT).show()
                } catch (e: Exception) {}
            }
        }
    }
}
