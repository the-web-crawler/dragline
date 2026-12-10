package com.twc.dragline

import android.app.Activity
import android.app.AlertDialog
import android.os.Bundle
import android.text.InputType
import android.view.View
import android.widget.EditText
import android.widget.Switch
import android.widget.Toast
import org.json.JSONArray

/** One paired desktop: what it may do on this phone, and other ways to reach it. */
class DeviceActivity : Activity() {
    private lateinit var look: Look
    private lateinit var peer: String

    // feature key, title, what it lets the desktop do, the permission row it depends on (if any)
    private val features = listOf(
        arrayOf("clipboard", "Clipboard", "Copy on one, paste on the other.", ""),
        arrayOf("notifications", "Notifications", "Show this phone's notifications on the desktop; dismiss and reply from there.", "notifications"),
        arrayOf("sms", "Text messages", "Read and send texts.", "sms"),
        arrayOf("contacts", "Contacts", "Show names for numbers.", "contacts"),
        arrayOf("calls", "Calls", "See who is calling; answer, hang up and dial.", "calls"),
        arrayOf("files", "Files", "Browse, fetch and add files in this phone's storage.", "files"),
        arrayOf("screen", "Screen", "View this phone's screen. Android asks you each time.", ""),
        arrayOf("control", "Control", "Tap, swipe and type on this phone from the desktop.", "control"),
        arrayOf("ring", "Ring", "Make this phone ring so you can find it.", ""),
    )

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Hub.init(this)
        look = Look(this)
        peer = intent.getStringExtra("peer") ?: run { finish(); return }
    }

    override fun onResume() { super.onResume(); render() }
    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) { render() }

    private fun render() {
        val p = Hub.peers.firstOrNull { it.id == peer } ?: run { finish(); return }
        val rec = Hub.call("op" to "peer", "peer" to peer)
        val allow = rec.optJSONObject("allow")
        val col = page(look, p.name, if (p.up) "Connected · ${rungName(p.rung)}" else "Not connected right now")

        col.add(look.text("What this desktop may do", 13f, look.dim, true), top = 22)
        val c = look.card().apply { setPadding(look.dp(16), look.dp(4), look.dp(16), look.dp(4)) }
        for ((i, f) in features.withIndex()) {
            val perm = Perms.all.firstOrNull { it.key == f[3] }
            val granted = perm?.granted?.invoke(this) ?: true
            val row = look.row().apply { setPadding(0, look.dp(10), 0, look.dp(10)) }
            val texts = look.column()
            texts.add(look.text(f[1], 15f, look.ink, true))
            texts.add(look.text(f[2], 13f, look.dim), top = 2)
            if (!granted) texts.add(look.text("Android has not allowed this yet.", 13f, look.warn), top = 2)
            row.add(texts, 0, WRAP, 1f)
            if (!granted) row.add(look.button("Allow") { perm!!.ask(this) }, WRAP, left = 8)
            val sw = Switch(this).apply { isChecked = allow?.optBoolean(f[0], true) ?: true }
            sw.setOnCheckedChangeListener { _, on ->
                Hub.io.execute { Hub.call("op" to "allow", "peer" to peer, "key" to f[0], "value" to on); Hub.sendInfo(peer) }
            }
            row.add(sw, WRAP, left = 8)
            c.add(row)
            if (i < features.size - 1) c.add(View(this).apply { setBackgroundColor(look.line) }, FILL, 1)
        }
        col.add(c, top = 8)

        fun listEditor(title: String, help: String, key: String, op: String, field: String, hint: String) {
            col.add(look.text(title, 13f, look.dim, true), top = 24)
            col.add(look.text(help, 13f, look.dim), top = 4)
            val arr = rec.optJSONArray(key) ?: JSONArray()
            val edit = EditText(this).apply {
                setText((0 until arr.length()).joinToString("\n") { arr.getString(it) })
                this.hint = hint; textSize = 15f; setTextColor(look.ink); setHintTextColor(look.dim); minLines = 2
                inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_VARIATION_URI
                background = look.round(look.card, 10f, look.line); setPadding(look.dp(14), look.dp(12), look.dp(14), look.dp(12))
            }
            col.add(edit, top = 8)
            col.add(look.button("Save") {
                val lines = edit.text.toString().split('\n', ',', ' ').map { it.trim() }.filter { it.isNotEmpty() }
                Hub.io.execute { Hub.call("op" to op, "peer" to peer, field to JSONArray(lines)) }
                Toast.makeText(this, "Saved", Toast.LENGTH_SHORT).show()
            }, WRAP, top = 8)
        }
        listEditor("Other addresses", "Dragline already tries the local network and every address the desktop has reported (including Tailscale). Add a DNS name or a forwarded port here if you have one, one per line.",
            "manual", "manual", "hosts", "home.example.org:47120")
        listEditor("Relays", "A relay joins the two devices when nothing else works. It only ever sees encrypted data. One host:port per line.",
            "relays", "relays", "relays", "relay.example.org:47123")

        col.add(look.button("Unpair ${p.name}") {
            AlertDialog.Builder(this).setMessage("Unpair ${p.name}? Both devices forget each other; pairing again needs a new code.")
                .setPositiveButton("Unpair") { _, _ -> Hub.io.execute { Hub.call("op" to "unpair", "peer" to peer); Hub.refreshPeers() }; finish() }
                .setNegativeButton("Cancel", null).show()
        }.apply { setTextColor(look.bad) }, top = 28)
    }
}
