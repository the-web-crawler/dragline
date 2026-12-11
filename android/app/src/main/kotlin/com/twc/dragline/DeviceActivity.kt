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

/** One paired desktop: what goes which way between it and this phone, and other ways to reach it. */
class DeviceActivity : Activity() {
    private lateinit var look: Look
    private lateinit var peer: String

    /** One direction of one item: the local switch behind it and what it depends on. */
    private class Dir(val key: String, val what: String, val perm: String = "")
    private class Item(val title: String, val toComputer: Dir?, val toPhone: Dir?)

    // Phone → computer switches are this phone's `send` half; computer → phone ones its `allow` half.
    private val items = listOf(
        Item("Clipboard", Dir("clipboard", "What you copy here can be pasted on the computer."), Dir("clipboard", "What is copied on the computer can be pasted here.")),
        Item("Notifications", Dir("notifications", "This phone's notifications show on the computer; dismiss and reply from there.", "notifications"),
            Dir("notifications", "The computer's notifications show here.", "post")),
        Item("Files", Dir("files", "Browse the computer's shared folders from this phone."), Dir("files", "The computer can browse, fetch and add files in this phone's storage.", "files")),
        Item("Screen", Dir("screen", "See the computer's screen here."), Dir("screen", "The computer can see this phone's screen. Android asks you each time.")),
        Item("Control", Dir("input", "Use this phone as the computer's touchpad and keyboard."), Dir("control", "The computer can tap, swipe and type on this phone.", "control")),
        Item("Links and shared files", Dir("open", "Share links, text and files to the computer."), Dir("open", "Links and text sent from the computer show up here.", "post")),
        Item("Terminal", Dir("terminal", "Open a terminal on the computer from this phone. It starts switched off on the computer; turn it on there, in Dragline's settings for this phone."), null),
        Item("Text messages", null, Dir("sms", "The computer can read and send texts.", "sms")),
        Item("Contacts", null, Dir("contacts", "The computer can show your contacts and their photos.", "contacts")),
        Item("Changing contacts", null, Dir("contactedit", "The computer can add, change and delete contacts.", "contactedit")),
        Item("Calls", null, Dir("calls", "The computer sees who is calling and can answer, hang up and dial.", "calls")),
        Item("Ring", null, Dir("ring", "The computer can make this phone ring so you can find it.")),
    )

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Hub.init(this)
        look = Look(this)
        peer = intent.getStringExtra("peer") ?: run { finish(); return }
    }

    // The computer changed one of its halves: redraw the notes, staying where the user was.
    private val uiListener: (String, org.json.JSONObject?) -> Unit = { topic, _ ->
        if (topic == "info") {
            val y = (findViewById<View>(android.R.id.content) as? android.view.ViewGroup)?.getChildAt(0)?.scrollY ?: 0
            render()
            (findViewById<View>(android.R.id.content) as? android.view.ViewGroup)?.getChildAt(0)?.let { v -> v.post { v.scrollTo(0, y) } }
        }
    }
    override fun onStart() { super.onStart(); Hub.listeners += uiListener }
    override fun onStop() { Hub.listeners -= uiListener; super.onStop() }

    override fun onResume() { super.onResume(); render() }
    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) { render() }

    private fun render() {
        val p = Hub.peers.firstOrNull { it.id == peer } ?: run { finish(); return }
        val rec = Hub.call("op" to "peer", "peer" to peer)
        val allow = rec.optJSONObject("allow")
        val sendMap = rec.optJSONObject("send")
        val col = page(look, p.name, if (p.up) "Connected · ${rungName(p.rung)}" else "Not connected right now")

        col.add(look.text("What goes which way", 13f, look.dim, true), top = 22)
        col.add(look.text("Each direction has a switch here and one on the computer. Something flows only when both are on.", 13f, look.dim), top = 4)
        Perms.restrictedHelp(this, look)?.let { col.add(it, top = 10) }
        val c = look.card().apply { setPadding(look.dp(16), look.dp(4), look.dp(16), look.dp(4)) }
        for ((i, item) in items.withIndex()) {
            val block = look.column().apply { setPadding(0, look.dp(12), 0, look.dp(10)) }
            block.add(look.text(item.title, 15f, look.ink, true))
            fun dirRow(d: Dir, toComputer: Boolean) {
                val perm = Perms.all.firstOrNull { it.key == d.perm }
                val granted = perm?.granted?.invoke(this) ?: true
                val on = (if (toComputer) sendMap else allow)?.optBoolean(d.key, true) ?: true
                val remoteOn = if (toComputer) Hub.remoteAllows(peer, d.key) else Hub.remoteSends(peer, d.key)
                val row = look.row().apply { setPadding(0, look.dp(6), 0, look.dp(2)) }
                val texts = look.column()
                texts.add(look.text(if (toComputer) "Phone → computer" else "Computer → phone", 13f, look.accent, true))
                texts.add(look.text(d.what, 13f, look.dim), top = 1)
                if (!granted) texts.add(look.text("Android has not allowed this yet.", 13f, look.warn), top = 2)
                val note = look.text("Off on the computer", 13f, look.warn)
                note.visibility = if (on && !remoteOn) View.VISIBLE else View.GONE
                texts.add(note, top = 2)
                row.add(texts, 0, WRAP, 1f)
                if (!granted) row.add(look.button("Allow") { perm!!.ask(this) }, WRAP, left = 8)
                val sw = Switch(this).apply { isChecked = on; contentDescription = "${item.title}, ${if (toComputer) "phone to computer" else "computer to phone"}" }
                sw.setOnCheckedChangeListener { _, v ->
                    note.visibility = if (v && !remoteOn) View.VISIBLE else View.GONE
                    Hub.io.execute {
                        Hub.call("op" to (if (toComputer) "sendto" else "allow"), "peer" to peer, "key" to d.key, "value" to v)
                        Hub.sendInfo(peer)
                        if (toComputer && d.key == "notifications") NotifService.syncTo(peer)
                        if (!toComputer && d.key == "notifications" && !v) FromDesktop.clear(peer)
                    }
                }
                row.add(sw, WRAP, left = 8)
                block.add(row)
            }
            item.toComputer?.let { dirRow(it, true) }
            item.toPhone?.let { dirRow(it, false) }
            c.add(block)
            if (i < items.size - 1) c.add(View(this).apply { setBackgroundColor(look.line) }, FILL, 1)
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
