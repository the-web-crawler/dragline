package com.twc.dragline

import android.content.ContentProviderOperation
import android.content.ContentResolver
import android.content.ContentUris
import android.content.Context
import android.provider.ContactsContract
import android.provider.ContactsContract.CommonDataKinds.Email
import android.provider.ContactsContract.CommonDataKinds.Phone
import android.provider.ContactsContract.CommonDataKinds.StructuredName
import android.provider.ContactsContract.Data
import android.provider.ContactsContract.RawContacts
import org.json.JSONArray
import org.json.JSONObject

/** The phone's address book for the desktop: listing, photos, and (behind its own switch) changes. */
object People {
    fun handle(peer: String, t: String, h: JSONObject) {
        val ctx = Hub.app
        when (t) {
            "contacts.list" -> {
                if (!Hub.gate(peer, h, "contacts", Perms.contacts(ctx), "Contacts")) return
                Hub.reply(peer, h, jo("contacts" to list(ctx), "editable" to (Hub.allowed(peer, "contactedit") && Perms.contactEdit(ctx))))
            }
            "contacts.photo" -> {
                if (!Hub.gate(peer, h, "contacts", Perms.contacts(ctx), "Contacts")) return
                val uri = ContentUris.withAppendedId(ContactsContract.Contacts.CONTENT_URI, h.optLong("contact"))
                val bytes = try {
                    ContactsContract.Contacts.openContactPhotoInputStream(ctx.contentResolver, uri, h.optBoolean("big"))?.use { it.readBytes() }
                } catch (e: Exception) { null }
                if (bytes == null || bytes.isEmpty()) Hub.replyErr(peer, h, "failed", "No photo")
                else Hub.reply(peer, h, jo("mime" to "image/jpeg"), bytes, bulk = true)
            }
            "contacts.save", "contacts.delete" -> {
                if (!Hub.gate(peer, h, "contactedit", Perms.contactEdit(ctx), "Changing contacts")) return
                try {
                    if (t == "contacts.save") Hub.reply(peer, h, jo("contact" to save(ctx, h)))
                    else {
                        val n = ctx.contentResolver.delete(ContentUris.withAppendedId(ContactsContract.Contacts.CONTENT_URI, h.optLong("contact")), null, null)
                        if (n > 0) Hub.reply(peer, h) else Hub.replyErr(peer, h, "failed", "That contact is no longer on the phone")
                    }
                    Sms.forgetNames()
                } catch (e: Exception) {
                    Hub.replyErr(peer, h, "failed", e.message ?: "The phone could not change the contact")
                }
            }
            else -> Hub.replyErr(peer, h, "unsupported", "Unknown contacts request")
        }
    }

    private fun digits(s: String) = s.filter { it.isDigit() || it == '+' }

    private fun list(ctx: Context): JSONArray {
        val cr = ctx.contentResolver
        class Row(val o: JSONObject, val visible: Boolean, val phones: JSONArray = JSONArray(), val emails: JSONArray = JSONArray(), val seen: HashSet<String> = HashSet())
        val byId = LinkedHashMap<Long, Row>()
        cr.query(ContactsContract.Contacts.CONTENT_URI, arrayOf("_id", "display_name", "photo_id", "starred", "in_visible_group"), null, null, "display_name COLLATE LOCALIZED ASC")?.use { q ->
            while (q.moveToNext()) {
                val photo = if (q.isNull(2)) 0L else q.getLong(2)
                // The photo's own id rides along so a changed photo gets a new address on the desktop.
                byId[q.getLong(0)] = Row(jo("id" to q.getLong(0), "name" to (q.getString(1) ?: ""), "photo" to (if (photo > 0) photo.toString() else ""), "starred" to (q.getInt(3) != 0)), q.getInt(4) != 0)
            }
        }
        val res = ctx.resources
        cr.query(Data.CONTENT_URI, arrayOf(Data.CONTACT_ID, Data.MIMETYPE, Data.DATA1, Data.DATA2, Data.DATA3),
            Data.MIMETYPE + " IN (?,?)", arrayOf(Phone.CONTENT_ITEM_TYPE, Email.CONTENT_ITEM_TYPE), null)?.use { q ->
            while (q.moveToNext()) {
                val row = byId[q.getLong(0)] ?: continue
                val value = (q.getString(2) ?: continue).trim()
                if (value.isEmpty()) continue
                val type = if (q.isNull(3)) 0 else q.getInt(3)
                val custom = q.getString(4) ?: ""
                if (q.getString(1) == Phone.CONTENT_ITEM_TYPE) {
                    // One person is often several linked entries repeating the same number.
                    if (!row.seen.add("p" + digits(value).takeLast(9))) continue
                    row.phones.put(jo("number" to value, "type" to type, "custom" to custom, "label" to Phone.getTypeLabel(res, type, custom).toString()))
                } else {
                    if (!row.seen.add("e" + value.lowercase())) continue
                    row.emails.put(jo("address" to value, "type" to type, "custom" to custom, "label" to Email.getTypeLabel(res, type, custom).toString()))
                }
            }
        }
        val out = JSONArray()
        for (row in byId.values) {
            val named = row.o.optString("name").isNotEmpty()
            if (row.phones.length() == 0 && (!row.visible || !named)) continue
            val numbers = JSONArray()
            for (i in 0 until row.phones.length()) numbers.put(row.phones.getJSONObject(i).getString("number").replace(" ", ""))
            out.put(row.o.put("numbers", numbers).put("phones", row.phones).put("emails", row.emails))
        }
        return out
    }

    /** New contacts go where most of the phone's contacts already live: its Google account if it has one, else the phone itself. */
    private fun homeAccount(cr: ContentResolver): Pair<String?, String?> {
        val counts = HashMap<String, Int>()
        try {
            cr.query(RawContacts.CONTENT_URI, arrayOf(RawContacts.ACCOUNT_NAME), RawContacts.ACCOUNT_TYPE + "=? AND " + RawContacts.DELETED + "=0", arrayOf("com.google"), null)?.use { q ->
                while (q.moveToNext()) q.getString(0)?.let { counts[it] = (counts[it] ?: 0) + 1 }
            }
        } catch (e: Exception) {}
        val best = counts.maxByOrNull { it.value }?.key ?: return null to null
        return best to "com.google"
    }

    private fun save(ctx: Context, h: JSONObject): Long {
        val cr = ctx.contentResolver
        val id = h.optLong("contact", 0)
        val name = h.optString("name").trim()
        val phones = h.optJSONArray("phones") ?: JSONArray()
        val emails = h.optJSONArray("emails") ?: JSONArray()
        if (name.isEmpty() && phones.length() == 0 && emails.length() == 0) throw IllegalArgumentException("A contact needs a name, a number or an email address")
        val ops = ArrayList<ContentProviderOperation>()
        // Rows are attached either to the entry created by operation 0, or to an existing entry.
        var raw = 0L
        fun insert(mime: String): ContentProviderOperation.Builder {
            val b = ContentProviderOperation.newInsert(Data.CONTENT_URI).withValue(Data.MIMETYPE, mime)
            return if (raw == 0L) b.withValueBackReference(Data.RAW_CONTACT_ID, 0) else b.withValue(Data.RAW_CONTACT_ID, raw)
        }
        if (id == 0L) {
            val (accName, accType) = homeAccount(cr)
            ops += ContentProviderOperation.newInsert(RawContacts.CONTENT_URI).withValue(RawContacts.ACCOUNT_NAME, accName).withValue(RawContacts.ACCOUNT_TYPE, accType).build()
            if (name.isNotEmpty()) ops += insert(StructuredName.CONTENT_ITEM_TYPE).withValue(StructuredName.DISPLAY_NAME, name).build()
        } else {
            raw = cr.query(RawContacts.CONTENT_URI, arrayOf(RawContacts._ID), RawContacts.CONTACT_ID + "=? AND " + RawContacts.DELETED + "=0", arrayOf(id.toString()), RawContacts._ID)
                ?.use { if (it.moveToFirst()) it.getLong(0) else 0L } ?: 0L
            if (raw == 0L) throw IllegalStateException("That contact is no longer on the phone")
            val nameSel = Data.CONTACT_ID + "=? AND " + Data.MIMETYPE + "=?"
            val nameArgs = arrayOf(id.toString(), StructuredName.CONTENT_ITEM_TYPE)
            val current = cr.query(Data.CONTENT_URI, arrayOf(StructuredName.DISPLAY_NAME), nameSel, nameArgs, null)?.use { q ->
                val all = ArrayList<String>(); while (q.moveToNext()) all += q.getString(0) ?: ""; all
            } ?: ArrayList()
            // Left alone when unchanged, so a name stored in parts (given, family, prefix) stays as it was.
            if (current.isEmpty() && name.isNotEmpty()) ops += insert(StructuredName.CONTENT_ITEM_TYPE).withValue(StructuredName.DISPLAY_NAME, name).build()
            else if (current.any { it != name }) ops += ContentProviderOperation.newUpdate(Data.CONTENT_URI).withSelection(nameSel, nameArgs)
                .withValue(StructuredName.DISPLAY_NAME, name).withValue(StructuredName.GIVEN_NAME, null).withValue(StructuredName.FAMILY_NAME, null)
                .withValue(StructuredName.MIDDLE_NAME, null).withValue(StructuredName.PREFIX, null).withValue(StructuredName.SUFFIX, null).build()
            // Numbers and addresses are replaced as a set.
            for (mime in listOf(Phone.CONTENT_ITEM_TYPE, Email.CONTENT_ITEM_TYPE))
                ops += ContentProviderOperation.newDelete(Data.CONTENT_URI).withSelection(Data.CONTACT_ID + "=? AND " + Data.MIMETYPE + "=?", arrayOf(id.toString(), mime)).build()
        }
        for (i in 0 until phones.length()) {
            val p = phones.getJSONObject(i)
            val number = p.optString("number").trim()
            if (number.isEmpty()) continue
            val type = p.optInt("type", Phone.TYPE_MOBILE).let { if (it == 0 && p.optString("custom").isEmpty()) Phone.TYPE_OTHER else it }
            ops += insert(Phone.CONTENT_ITEM_TYPE).withValue(Phone.NUMBER, number).withValue(Phone.TYPE, type).withValue(Phone.LABEL, p.optString("custom").ifEmpty { null }).build()
        }
        for (i in 0 until emails.length()) {
            val e = emails.getJSONObject(i)
            val address = e.optString("address").trim()
            if (address.isEmpty()) continue
            val type = e.optInt("type", Email.TYPE_HOME).let { if (it == 0 && e.optString("custom").isEmpty()) Email.TYPE_OTHER else it }
            ops += insert(Email.CONTENT_ITEM_TYPE).withValue(Email.ADDRESS, address).withValue(Email.TYPE, type).withValue(Email.LABEL, e.optString("custom").ifEmpty { null }).build()
        }
        val results = cr.applyBatch(ContactsContract.AUTHORITY, ops)
        if (id != 0L) return id
        val rawId = ContentUris.parseId(results[0].uri ?: throw IllegalStateException("The phone did not save the contact"))
        return cr.query(RawContacts.CONTENT_URI, arrayOf(RawContacts.CONTACT_ID), RawContacts._ID + "=?", arrayOf(rawId.toString()), null)?.use { if (it.moveToFirst()) it.getLong(0) else 0L } ?: 0L
    }
}
