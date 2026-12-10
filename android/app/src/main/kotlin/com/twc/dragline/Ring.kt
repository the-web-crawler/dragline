package com.twc.dragline

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.media.AudioAttributes
import android.media.AudioManager
import android.media.MediaPlayer
import android.media.RingtoneManager

/** "Find my phone": rings at full alarm volume, whatever the ringer mode, until stopped. */
object Ring {
    private var player: MediaPlayer? = null
    private var savedVolume = -1
    private val stopLater = Runnable { set(false) }

    @Synchronized
    fun set(on: Boolean) {
        val ctx = Hub.app
        val am = ctx.getSystemService(AudioManager::class.java)
        val nm = ctx.getSystemService(NotificationManager::class.java)
        Hub.main.removeCallbacks(stopLater)
        if (!on) {
            try { player?.stop(); player?.release() } catch (e: Exception) {}
            player = null
            if (savedVolume >= 0) try { am.setStreamVolume(AudioManager.STREAM_ALARM, savedVolume, 0) } catch (e: Exception) {}
            savedVolume = -1
            nm.cancel(40)
            return
        }
        if (player != null) return
        try {
            savedVolume = am.getStreamVolume(AudioManager.STREAM_ALARM)
            am.setStreamVolume(AudioManager.STREAM_ALARM, am.getStreamMaxVolume(AudioManager.STREAM_ALARM), 0)
            val uri = RingtoneManager.getDefaultUri(RingtoneManager.TYPE_ALARM) ?: RingtoneManager.getDefaultUri(RingtoneManager.TYPE_RINGTONE)
            player = MediaPlayer().apply {
                setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_ALARM).setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION).build())
                setDataSource(ctx, uri); isLooping = true; prepare(); start()
            }
        } catch (e: Exception) { player = null }
        nm.createNotificationChannel(NotificationChannel("ring", "Find my phone", NotificationManager.IMPORTANCE_HIGH))
        val stop = PendingIntent.getBroadcast(ctx, 40, Intent(ctx, RingStop::class.java), PendingIntent.FLAG_IMMUTABLE)
        nm.notify(40, Notification.Builder(ctx, "ring").setSmallIcon(R.drawable.ic_stat).setContentTitle("Your desktop is ringing this phone")
            .setContentText("Tap to stop").setContentIntent(stop).setDeleteIntent(stop).setAutoCancel(true)
            .addAction(Notification.Action.Builder(null, "Stop", stop).build()).build())
        Hub.main.postDelayed(stopLater, 90_000)
    }
}

class RingStop : BroadcastReceiver() {
    override fun onReceive(ctx: Context, intent: Intent) { Hub.init(ctx); Ring.set(false) }
}
