package com.twc.dragline

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.media.AudioManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.CallLog
import android.telecom.TelecomManager
import android.telephony.TelephonyManager
import org.json.JSONArray
import org.json.JSONObject

/** Call state to the desktop; answer, hang up, silence and dial from it. Audio stays on the phone. */
object Calls {
    @Volatile private var state = "idle"
    @Volatile private var number = ""
    private var watching = false
    private var mutedRing = false

    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(c: Context, i: Intent) {
            val s = when (i.getStringExtra(TelephonyManager.EXTRA_STATE)) {
                TelephonyManager.EXTRA_STATE_RINGING -> "ringing"
                TelephonyManager.EXTRA_STATE_OFFHOOK -> "active"
                else -> "idle"
            }
            // The broadcast comes twice, once without the number; keep the one we have.
            @Suppress("DEPRECATION")
            val n = i.getStringExtra(TelephonyManager.EXTRA_INCOMING_NUMBER)
            if (!n.isNullOrEmpty()) number = n
            if (s == "idle") { number = ""; unmuteRing(c) }
            if (s != state || !n.isNullOrEmpty()) { state = s; Hub.io.execute { broadcast() } }
        }
    }

    fun watch(ctx: Context) {
        if (watching || !Perms.has(ctx, android.Manifest.permission.READ_PHONE_STATE)) return
        watching = true
        ctx.applicationContext.registerReceiver(receiver, IntentFilter(TelephonyManager.ACTION_PHONE_STATE_CHANGED))
    }

    private fun head() = jo("t" to "call.state", "state" to state, "number" to number, "name" to (if (number.isEmpty()) "" else Sms.nameOf(number) ?: ""))
    private fun broadcast() { Hub.sendAll("calls", head()) }
    fun sendState(peer: String) { if (watching && Hub.allowed(peer, "calls")) Hub.send(peer, head()) }

    private fun unmuteRing(c: Context) {
        if (!mutedRing) return
        mutedRing = false
        try { c.getSystemService(AudioManager::class.java).adjustStreamVolume(AudioManager.STREAM_RING, AudioManager.ADJUST_UNMUTE, 0) } catch (e: Exception) {}
    }

    fun handle(peer: String, t: String, h: JSONObject) {
        val ctx = Hub.app
        if (!Hub.gate(peer, h, "calls", Perms.calls(ctx), "Phone calls")) return
        val telecom = ctx.getSystemService(TelecomManager::class.java)
        try {
            when (t) {
                "call.log" -> { Hub.reply(peer, h, jo("calls" to log(ctx, h.optInt("limit", 100)))); return }
                "call.dial" -> {
                    val n = h.optString("number").trim()
                    if (n.isEmpty()) { Hub.replyErr(peer, h, "failed", "No number given"); return }
                    number = n
                    telecom.placeCall(Uri.fromParts("tel", n, null), Bundle())
                }
                "call.answer" -> @Suppress("DEPRECATION") telecom.acceptRingingCall()
                "call.end" -> if (Build.VERSION.SDK_INT >= 28) @Suppress("DEPRECATION") telecom.endCall()
                    else { Hub.replyErr(peer, h, "unsupported", "Hanging up needs Android 9 or newer"); return }
                "call.silence" -> try { telecom.silenceRinger() } catch (e: SecurityException) {
                    // Only the default dialer may silence the ringer directly; muting the ring stream has the same effect.
                    ctx.getSystemService(AudioManager::class.java).adjustStreamVolume(AudioManager.STREAM_RING, AudioManager.ADJUST_MUTE, 0)
                    mutedRing = true
                }
                else -> { Hub.replyErr(peer, h, "unsupported", "Unknown call request"); return }
            }
            Hub.reply(peer, h)
        } catch (e: SecurityException) {
            Hub.replyErr(peer, h, "permission", "Android refused: ${e.message}")
        }
    }

    private fun log(ctx: Context, limit: Int): JSONArray {
        val out = JSONArray()
        val cols = arrayOf(CallLog.Calls.NUMBER, CallLog.Calls.CACHED_NAME, CallLog.Calls.TYPE, CallLog.Calls.DATE, CallLog.Calls.DURATION)
        ctx.contentResolver.query(CallLog.Calls.CONTENT_URI, cols, null, null, CallLog.Calls.DATE + " DESC")?.use { c ->
            while (c.moveToNext() && out.length() < limit.coerceIn(1, 1000)) {
                val num = c.getString(0) ?: ""
                val type = when (c.getInt(2)) {
                    CallLog.Calls.INCOMING_TYPE -> "in"; CallLog.Calls.OUTGOING_TYPE -> "out"
                    CallLog.Calls.MISSED_TYPE -> "missed"; CallLog.Calls.REJECTED_TYPE, CallLog.Calls.BLOCKED_TYPE -> "rejected"
                    else -> "in"
                }
                out.put(jo("number" to num, "name" to (c.getString(1) ?: Sms.nameOf(num) ?: ""), "type" to type, "date" to c.getLong(3), "duration" to c.getLong(4)))
            }
        }
        return out
    }
}
