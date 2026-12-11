package com.twc.dragline

import android.app.Activity
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.database.ContentObserver
import android.net.Uri
import android.os.Build
import android.provider.ContactsContract
import android.provider.Telephony
import android.telephony.SmsManager
import android.telephony.SubscriptionManager
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.ConcurrentHashMap

/** Text messages: the phone's own SMS/MMS store, read for the desktop; sending through the phone's radio. */
object Sms {
    private val canonical = ConcurrentHashMap<String, String>()
    /** The last conversation list and the limit it was built with; dropped when a message arrives or changes. */
    @Volatile private var threadsMemo: Pair<Int, JSONArray>? = null
    private var lastSmsId = -1L
    private var lastMmsId = -1L
    private var observer: ContentObserver? = null
    private val scan = Runnable { Hub.io.execute { scanNew() } }

    // ---- contacts ----

    // Names come from one pass over the address book, kept for a few minutes: asking
    // Android about each number separately costs tens of milliseconds a time, which
    // made a long conversation list take many seconds.
    @Volatile private var book: Map<String, String>? = null
    @Volatile private var bookAt = 0L
    private fun tail(number: String): String = number.filter { it.isDigit() }.takeLast(9)

    private fun loadBook(): Map<String, String> {
        val now = android.os.SystemClock.elapsedRealtime()
        book?.let { if (now - bookAt < 5 * 60_000) return it }
        val m = HashMap<String, String>()
        try {
            val cols = arrayOf(ContactsContract.CommonDataKinds.Phone.DISPLAY_NAME, ContactsContract.CommonDataKinds.Phone.NUMBER)
            Hub.app.contentResolver.query(ContactsContract.CommonDataKinds.Phone.CONTENT_URI, cols, null, null, null)?.use { c ->
                while (c.moveToNext()) {
                    val t = tail(c.getString(1) ?: continue)
                    if (t.length >= 5) m.putIfAbsent(t, c.getString(0) ?: continue)
                }
            }
        } catch (e: Exception) {}
        book = m; bookAt = now
        return m
    }

    fun nameOf(number: String): String? {
        if (number.isEmpty() || !Perms.contacts(Hub.app)) return null
        val t = tail(number)
        // Short codes and sender names are not in anyone's address book.
        if (t.length < 5) return null
        return loadBook()[t]
    }

    /** Names were changed: look them up afresh. */
    fun forgetNames() { book = null; threadsMemo = null }

    fun sims(): JSONArray {
        val out = JSONArray()
        try {
            if (Perms.has(Hub.app, android.Manifest.permission.READ_PHONE_STATE)) {
                val sm = Hub.app.getSystemService(SubscriptionManager::class.java)
                sm?.activeSubscriptionInfoList?.forEach { out.put(jo("id" to it.subscriptionId, "name" to (it.displayName?.toString() ?: "SIM ${it.simSlotIndex + 1}"))) }
            }
        } catch (e: Exception) {}
        return out
    }

    // ---- requests ----

    fun handle(peer: String, t: String, h: JSONObject) {
        val ctx = Hub.app
        if (!Hub.gate(peer, h, "sms", Perms.sms(ctx), "Text messages")) return
        when (t) {
            "sms.threads" -> Hub.reply(peer, h, jo("threads" to threads(ctx, h.optInt("limit", 200))))
            "sms.messages" -> Hub.reply(peer, h, jo("messages" to messages(ctx, h.optLong("thread"), if (h.has("before")) h.optLong("before") else Long.MAX_VALUE, h.optInt("limit", 50))))
            "sms.send" -> send(ctx, peer, h)
            "sms.part" -> {
                // Not "id": that field carries the request's own number.
                val id = h.optString("part")
                val uri = Uri.parse("content://mms/part/$id")
                try {
                    val mime = ctx.contentResolver.query(uri, arrayOf("ct"), null, null, null)?.use { if (it.moveToFirst()) it.getString(0) else null } ?: "application/octet-stream"
                    val bytes = ctx.contentResolver.openInputStream(uri)?.use { it.readBytes() } ?: ByteArray(0)
                    // iPhones send HEIC, which desktop browsers cannot draw: hand over a JPEG instead.
                    val jpeg = if (mime.equals("image/heic", true) || mime.equals("image/heif", true)) try {
                        android.graphics.BitmapFactory.decodeByteArray(bytes, 0, bytes.size)?.let { bmp ->
                            java.io.ByteArrayOutputStream().also { bmp.compress(android.graphics.Bitmap.CompressFormat.JPEG, 90, it); bmp.recycle() }.toByteArray()
                        }
                    } catch (e: Throwable) { null } else null
                    if (bytes.size > 48 * 1024 * 1024) Hub.replyErr(peer, h, "failed", "Attachment too large")
                    else if (jpeg != null) Hub.reply(peer, h, jo("mime" to "image/jpeg"), jpeg, bulk = true)
                    else Hub.reply(peer, h, jo("mime" to mime), bytes, bulk = true)
                } catch (e: Exception) { Hub.replyErr(peer, h, "failed", "Attachment not found") }
            }
            else -> Hub.replyErr(peer, h, "unsupported", "Unknown text-message request")
        }
    }

    private fun addressesOf(cr: ContentResolver, recipientIds: String): List<String> =
        recipientIds.split(' ').filter { it.isNotBlank() }.mapNotNull { id ->
            // A recipient id always means the same address, so each is looked up once.
            canonical[id] ?: try {
                cr.query(Uri.parse("content://mms-sms/canonical-address/$id"), null, null, null, null)?.use { if (it.moveToFirst()) it.getString(0) else null }
            } catch (e: Exception) { null }?.also { canonical[id] = it }
        }

    // A group chat's only address is the chat's own identifier ("...@rcs.google.com"),
    // which names nobody. Who is in it is worked out from who has written in it.
    private fun isGroupId(addr: String) = addr.contains('@') && addr.substringAfter('@').startsWith("rcs.", true)
    private val groupMemo = ConcurrentHashMap<Long, Pair<Int, List<String>>>()

    private fun membersOf(cr: ContentResolver, thread: Long, count: Int): List<String> {
        groupMemo[thread]?.let { if (it.first == count) return it.second }
        val ids = ArrayList<Long>()
        try {
            cr.query(Telephony.Mms.CONTENT_URI, arrayOf("_id"), "thread_id=? AND msg_box=${Telephony.Mms.MESSAGE_BOX_INBOX}", arrayOf(thread.toString()), "date DESC LIMIT 60")?.use { c ->
                while (c.moveToNext()) ids += c.getLong(0)
            }
        } catch (e: Exception) {}
        val seen = LinkedHashSet<String>()
        var barren = 0
        for (id in ids) {
            // Most recent first; stop once a long run of messages has named nobody new.
            if (barren >= 25) break
            val from = try {
                cr.query(Uri.parse("content://mms/$id/addr"), arrayOf("address"), "type=137", null, null)?.use { a -> if (a.moveToFirst()) a.getString(0) else null }
            } catch (e: Exception) { null }
            if (from != null && from.any { it.isDigit() } && !isGroupId(from) && seen.none { tail(it) == tail(from) }) { seen += from; barren = 0 } else barren++
        }
        return seen.toList().also { groupMemo[thread] = count to it }
    }

    private fun threads(ctx: Context, limit: Int): JSONArray {
        threadsMemo?.let { if (it.first == limit) return it.second }
        val t0 = android.os.SystemClock.elapsedRealtime()
        val out = threadsNow(ctx, limit)
        Log.i(Hub.TAG, "conversation list: ${out.length()} in ${android.os.SystemClock.elapsedRealtime() - t0} ms")
        threadsMemo = limit to out
        return out
    }

    private fun threadsNow(ctx: Context, limit: Int): JSONArray {
        val cr = ctx.contentResolver
        val out = JSONArray()
        try {
            val uri = Uri.parse("content://mms-sms/conversations?simple=true")
            val cols = arrayOf("_id", "date", "message_count", "recipient_ids", "snippet", "read")
            // Ask for only as many rows as wanted where the provider allows it; a few
            // extra cover conversations skipped for having no address.
            val want = limit.coerceIn(1, 2000) + 20
            val cursor = try { cr.query(uri, cols, null, null, "date DESC LIMIT $want") } catch (e: Exception) { cr.query(uri, cols, null, null, "date DESC") }
            cursor?.use { c ->
                while (c.moveToNext() && out.length() < limit.coerceIn(1, 2000)) {
                    val addrs = addressesOf(cr, c.getString(3) ?: "")
                    if (addrs.isEmpty()) continue
                    val row = jo("id" to c.getLong(0), "addrs" to JSONArray(addrs), "names" to JSONArray(addrs.map { nameOf(it) ?: "" }),
                        "snippet" to (c.getString(4) ?: ""), "date" to c.getLong(1), "read" to (c.getInt(5) != 0), "count" to c.getInt(2))
                    if (addrs.all { isGroupId(it) }) {
                        val members = membersOf(cr, c.getLong(0), c.getInt(2))
                        row.put("group", true).put("members", JSONArray(members)).put("memberNames", JSONArray(members.map { nameOf(it) ?: "" }))
                    }
                    out.put(row)
                }
            }
            if (out.length() > 0) return out
        } catch (e: Exception) { Log.w(Hub.TAG, "simple conversations unavailable: $e") }
        // Some phones do not offer the combined view: build the list from the SMS table.
        val seen = HashSet<Long>()
        cr.query(Telephony.Sms.CONTENT_URI, arrayOf("thread_id", "address", "body", "date", "read"), null, null, "date DESC")?.use { c ->
            while (c.moveToNext() && out.length() < limit.coerceIn(1, 2000)) {
                val tid = c.getLong(0)
                if (!seen.add(tid)) continue
                val addr = c.getString(1) ?: ""
                out.put(jo("id" to tid, "addrs" to JSONArray(listOf(addr)), "names" to JSONArray(listOf(nameOf(addr) ?: "")),
                    "snippet" to (c.getString(2) ?: ""), "date" to c.getLong(3), "read" to (c.getInt(4) != 0), "count" to 0))
            }
        }
        return out
    }

    private fun smsRow(c: android.database.Cursor): JSONObject {
        // _id, thread_id, address, body, date, type, read, status
        val type = c.getInt(5)
        val out = type != Telephony.Sms.MESSAGE_TYPE_INBOX
        val status = when (type) {
            Telephony.Sms.MESSAGE_TYPE_OUTBOX, Telephony.Sms.MESSAGE_TYPE_QUEUED -> "sending"
            Telephony.Sms.MESSAGE_TYPE_FAILED -> "failed"
            Telephony.Sms.MESSAGE_TYPE_SENT -> if (c.getInt(7) == Telephony.Sms.STATUS_COMPLETE) "delivered" else "sent"
            else -> ""
        }
        val addr = c.getString(2) ?: ""
        return jo("id" to "s${c.getLong(0)}", "kind" to "sms", "thread" to c.getLong(1), "from" to (if (out) "" else addr), "to" to (if (out) addr else ""),
            "out" to out, "body" to (c.getString(3) ?: ""), "date" to c.getLong(4), "read" to (c.getInt(6) != 0), "status" to status, "parts" to JSONArray())
    }

    private val SMS_COLS = arrayOf("_id", "thread_id", "address", "body", "date", "type", "read", "status")

    private fun mmsRow(cr: ContentResolver, id: Long, thread: Long, dateSec: Long, box: Int, read: Boolean): JSONObject {
        val out = box != Telephony.Mms.MESSAGE_BOX_INBOX
        val body = StringBuilder()
        val parts = JSONArray()
        try {
            cr.query(Uri.parse("content://mms/part"), arrayOf("_id", "ct", "text", "name", "cl"), "mid=?", arrayOf(id.toString()), null)?.use { p ->
                while (p.moveToNext()) {
                    val ct = p.getString(1) ?: ""
                    when {
                        ct == "text/plain" -> p.getString(2)?.let { if (body.isNotEmpty()) body.append('\n'); body.append(it) }
                        ct == "application/smil" -> {}
                        else -> parts.put(jo("id" to p.getLong(0).toString(), "mime" to ct, "name" to (p.getString(3) ?: p.getString(4) ?: "")))
                    }
                }
            }
        } catch (e: Exception) {}
        var from = ""
        if (!out) try {
            // Address type 137 is the sender.
            cr.query(Uri.parse("content://mms/$id/addr"), arrayOf("address", "type"), "type=137", null, null)?.use { a -> if (a.moveToFirst()) from = a.getString(0) ?: "" }
        } catch (e: Exception) {}
        return jo("id" to "m$id", "kind" to "mms", "thread" to thread, "from" to from, "out" to out, "body" to body.toString(),
            "date" to dateSec * 1000, "read" to read, "status" to (if (out) "sent" else ""), "parts" to parts)
    }

    private fun messages(ctx: Context, thread: Long, before: Long, limit: Int): JSONArray {
        val cr = ctx.contentResolver
        val n = limit.coerceIn(1, 500)
        val list = ArrayList<JSONObject>()
        cr.query(Telephony.Sms.CONTENT_URI, SMS_COLS, "thread_id=? AND date<?", arrayOf(thread.toString(), before.toString()), "date DESC")?.use { c ->
            while (c.moveToNext() && list.size < n) list += smsRow(c)
        }
        try {
            val beforeSec = if (before == Long.MAX_VALUE) Long.MAX_VALUE else before / 1000
            var k = 0
            cr.query(Telephony.Mms.CONTENT_URI, arrayOf("_id", "thread_id", "date", "msg_box", "read"), "thread_id=? AND date<?", arrayOf(thread.toString(), beforeSec.toString()), "date DESC")?.use { c ->
                while (c.moveToNext() && k++ < n) list += mmsRow(cr, c.getLong(0), c.getLong(1), c.getLong(2), c.getInt(3), c.getInt(4) != 0)
            }
        } catch (e: Exception) { Log.w(Hub.TAG, "mms: $e") }
        list.sortBy { it.optLong("date") }
        val out = JSONArray()
        for (m in list.takeLast(n)) {
            if (!m.optBoolean("out")) m.put("name", nameOf(m.optString("from")) ?: "")
            out.put(m)
        }
        return out
    }

    // ---- sending ----

    private fun handledCids(): MutableList<String> = (Hub.prefs.getString("sms_cids", "") ?: "").split('\n').filter { it.isNotEmpty() }.toMutableList()

    private fun send(ctx: Context, peer: String, h: JSONObject) {
        val to = h.optJSONArray("to") ?: JSONArray()
        val body = h.optString("body")
        val cid = h.optString("cid")
        if (to.length() == 0 || body.isEmpty()) { Hub.replyErr(peer, h, "failed", "A text needs a recipient and a message"); return }
        if (isGroupId(to.optString(0))) { Hub.replyErr(peer, h, "unsupported", "Group chats can be read here, but a message to one has to be sent from the phone"); return }
        if (to.length() > 1) { Hub.replyErr(peer, h, "unsupported", "Group messages (MMS) cannot be sent from the desktop yet"); return }
        synchronized(this) {
            // A request replayed after a reconnect must not send the text twice.
            val seen = handledCids()
            if (cid.isNotEmpty()) {
                if (cid in seen) { Hub.reply(peer, h, jo("queued" to true, "duplicate" to true)); return }
                seen += cid
                Hub.prefs.edit().putString("sms_cids", seen.takeLast(300).joinToString("\n")).apply()
            }
        }
        try {
            val base: SmsManager = if (Build.VERSION.SDK_INT >= 31) ctx.getSystemService(SmsManager::class.java) else @Suppress("DEPRECATION") SmsManager.getDefault()
            val mgr = if (h.has("sim") && !h.isNull("sim")) {
                if (Build.VERSION.SDK_INT >= 31) base.createForSubscriptionId(h.optInt("sim")) else @Suppress("DEPRECATION") SmsManager.getSmsManagerForSubscriptionId(h.optInt("sim"))
            } else base
            val parts = mgr.divideMessage(body)
            val sent = ArrayList<PendingIntent>(); val delivered = ArrayList<PendingIntent>()
            val flags = PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            for (i in parts.indices) {
                val code = (cid.hashCode() * 31 + i)
                val base2 = Intent(ctx, SmsStatus::class.java).putExtra("cid", cid).putExtra("peer", peer).putExtra("part", i).putExtra("parts", parts.size)
                sent += PendingIntent.getBroadcast(ctx, code, Intent(base2).setAction("sent"), flags)
                delivered += PendingIntent.getBroadcast(ctx, code, Intent(base2).setAction("delivered"), flags)
            }
            mgr.sendMultipartTextMessage(to.getString(0), null, parts, sent, delivered)
            Hub.reply(peer, h, jo("queued" to true))
        } catch (e: Exception) {
            Hub.replyErr(peer, h, "failed", e.message ?: "The phone could not send the text")
        }
    }

    // ---- watching for new messages ----

    private fun maxId(cr: ContentResolver, uri: Uri): Long = try {
        cr.query(uri, arrayOf("_id"), null, null, "_id DESC LIMIT 1")?.use { if (it.moveToFirst()) it.getLong(0) else 0L } ?: 0L
    } catch (e: Exception) { 0L }

    fun watch(ctx: Context) {
        if (observer != null || !Perms.sms(ctx)) return
        val cr = ctx.contentResolver
        lastSmsId = maxId(cr, Telephony.Sms.CONTENT_URI)
        lastMmsId = maxId(cr, Telephony.Mms.CONTENT_URI)
        observer = object : ContentObserver(Hub.main) {
            override fun onChange(selfChange: Boolean) {
                threadsMemo = null
                Hub.main.removeCallbacks(scan)
                Hub.main.postDelayed(scan, 400)
            }
        }
        try {
            cr.registerContentObserver(Uri.parse("content://mms-sms/"), true, observer!!)
            cr.registerContentObserver(Telephony.Sms.CONTENT_URI, true, observer!!)
        } catch (e: Exception) { Log.w(Hub.TAG, "sms observer: $e"); observer = null }
    }

    @Synchronized
    private fun scanNew() {
        val ctx = Hub.app
        if (!Perms.sms(ctx)) return
        val cr = ctx.contentResolver
        try {
            cr.query(Telephony.Sms.CONTENT_URI, SMS_COLS, "_id>?", arrayOf(lastSmsId.toString()), "_id ASC")?.use { c ->
                while (c.moveToNext()) {
                    lastSmsId = maxOf(lastSmsId, c.getLong(0))
                    val m = smsRow(c)
                    if (!m.optBoolean("out")) m.put("name", nameOf(m.optString("from")) ?: "")
                    Hub.sendAll("sms", jo("t" to "sms.event", "message" to m))
                }
            }
            cr.query(Telephony.Mms.CONTENT_URI, arrayOf("_id", "thread_id", "date", "msg_box", "read"), "_id>?", arrayOf(lastMmsId.toString()), "_id ASC")?.use { c ->
                while (c.moveToNext()) {
                    lastMmsId = maxOf(lastMmsId, c.getLong(0))
                    val m = mmsRow(cr, c.getLong(0), c.getLong(1), c.getLong(2), c.getInt(3), c.getInt(4) != 0)
                    if (!m.optBoolean("out")) m.put("name", nameOf(m.optString("from")) ?: "")
                    Hub.sendAll("sms", jo("t" to "sms.event", "message" to m))
                }
            }
        } catch (e: Exception) { Log.w(Hub.TAG, "sms scan: $e") }
    }
}

/** The radio's verdict on a text we sent. */
class SmsStatus : BroadcastReceiver() {
    override fun onReceive(ctx: Context, i: Intent) {
        Hub.init(ctx)
        val cid = i.getStringExtra("cid") ?: return
        val peer = i.getStringExtra("peer") ?: return
        // Report once per message: on the last part, or at once on any failure.
        val last = i.getIntExtra("part", 0) == i.getIntExtra("parts", 1) - 1
        val ok = resultCode == Activity.RESULT_OK
        val status = when {
            i.action == "delivered" -> if (last) "delivered" else return
            !ok -> "failed"
            last -> "sent"
            else -> return
        }
        val error = if (ok) "" else when (resultCode) {
            SmsManager.RESULT_ERROR_NO_SERVICE -> "No mobile service"
            SmsManager.RESULT_ERROR_RADIO_OFF -> "Mobile radio is off (airplane mode?)"
            SmsManager.RESULT_ERROR_NULL_PDU -> "The message could not be encoded"
            else -> "The network did not accept the message (code $resultCode)"
        }
        Hub.io.execute { Hub.send(peer, jo("t" to "sms.status", "cid" to cid, "status" to status, "error" to error)) }
    }
}
