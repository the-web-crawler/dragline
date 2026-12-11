package com.twc.dragline

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.os.Bundle
import android.view.View
import android.widget.LinearLayout
import android.widget.Toast
import org.json.JSONObject

/** Home: each paired desktop with what you can do with it, and what Android still needs to allow. */
class MainActivity : Activity() {
    private lateinit var look: Look
    private val uiListener: (String, JSONObject?) -> Unit = { topic, _ -> if (topic == "peers") render() }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Hub.init(this)
        look = Look(this)
        ConnectionService.ensure(this)
    }

    override fun onStart() { super.onStart(); Hub.listeners += uiListener }
    override fun onStop() { Hub.listeners -= uiListener; super.onStop() }

    override fun onResume() {
        super.onResume()
        // Permissions may have changed while the user was in Settings.
        if (Hub.started) Hub.io.execute { Files.applyRoots(); Sms.watch(this); Calls.watch(this); Hub.refreshPeers(); Hub.sendInfo() }
        render()
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) { onResume() }

    private fun render() {
        val col = page(look, "Dragline", if (Hub.paused) null else "This phone is ${Hub.deviceName}")
        if (Hub.paused) {
            val c = look.card()
            c.add(look.text("Paused", 18f, look.ink, true))
            c.add(look.text("Nothing is connected and nothing runs in the background until you resume.", 14f, look.dim), top = 6)
            c.add(look.button("Resume", true) {
                Hub.paused = false
                ConnectionService.ensure(this)
                Hub.main.postDelayed({ render() }, 600)
            }, top = 14)
            col.add(c, top = 18)
            return
        }

        val peers = Hub.peers
        if (peers.isEmpty()) {
            val c = look.card()
            c.add(look.text("No desktop yet", 18f, look.ink, true))
            c.add(look.text("On your computer run “dragline pair” (or open its Dragline page and choose Pair). It shows an eight-digit code to type here.", 14f, look.dim), top = 6)
            c.add(look.button("Pair a desktop", true) { startActivity(Intent(this, PairActivity::class.java)) }, top = 14)
            col.add(c, top = 18)
        }
        for (p in peers) {
            val c = look.card()
            val head = look.row()
            head.add(look.text(p.name, 19f, look.ink, true), 0, WRAP, 1f)
            head.add(if (p.up) look.badge(rungName(p.rung), look.accent) else look.badge("Reconnecting", look.warn), WRAP)
            c.add(head)
            val info = Hub.peerInfo[p.id]
            val line = when {
                !p.up -> "Not reachable right now. Dragline keeps trying on every network it knows."
                else -> listOfNotNull(info?.optString("os")?.takeIf { it.isNotEmpty() }, p.rtt?.let { "$it ms" }, p.label.takeIf { it.isNotEmpty() }).joinToString(" · ")
            }
            if (line.isNotEmpty()) c.add(look.text(line, 13f, look.dim), top = 4)

            fun open(cls: Class<*>, screen: Boolean = false) = startActivity(Intent(this, cls).putExtra("peer", p.id).putExtra("screen", screen))
            // A direction switched off for this desktop greys its button and says why.
            fun gated(key: String, label: String, primary: Boolean, go: () -> Unit) =
                if (Hub.sending(p.id, key)) look.button(label, primary) { go() }
                else look.button(label) { Toast.makeText(this, "Switched off for ${p.name}. Turn it on under Settings.", Toast.LENGTH_LONG).show() }.apply { alpha = 0.45f }
            val r1 = look.row()
            r1.add(gated("input", "Touchpad", true) { open(RemoteActivity::class.java) }, 0, WRAP, 1f)
            r1.add(gated("screen", "Screen", false) { open(RemoteActivity::class.java, true) }, 0, WRAP, 1f, left = 8)
            r1.add(gated("files", "Files", false) { open(FilesActivity::class.java) }, 0, WRAP, 1f, left = 8)
            c.add(r1, top = 14)
            val r2 = look.row()
            r2.add(gated("clipboard", "Send clipboard", false) { Toast.makeText(this, Clip.readAndSend(this, true), Toast.LENGTH_SHORT).show() }, 0, WRAP, 1f)
            // Shown once the computer's owner has switched it on there.
            if (Hub.remoteAllows(p.id, "terminal")) r2.add(gated("terminal", "Terminal", false) { open(TermActivity::class.java) }, 0, WRAP, 1f, left = 8)
            r2.add(look.button("Settings") { open(DeviceActivity::class.java) }, 0, WRAP, 1f, left = 8)
            c.add(r2, top = 8)
            col.add(c, top = 18)
        }
        if (peers.isNotEmpty()) col.add(look.button("Pair another desktop") { startActivity(Intent(this, PairActivity::class.java)) }, top = 12)

        // What Android has not yet allowed.
        val missing = Perms.all.filter { !it.granted(this) }
        if (missing.isNotEmpty()) {
            col.add(look.text("Still to allow", 13f, look.dim, true), top = 26)
            val c = look.card().apply { setPadding(look.dp(16), look.dp(6), look.dp(16), look.dp(6)) }
            for ((i, perm) in missing.withIndex()) {
                val row = look.row().apply { setPadding(0, look.dp(10), 0, look.dp(10)) }
                val texts = look.column()
                texts.add(look.text(perm.title, 15f, look.ink, true))
                texts.add(look.text(perm.why, 13f, look.dim), top = 2)
                row.add(texts, 0, WRAP, 1f)
                row.add(look.button("Allow") { perm.ask(this) }, WRAP, left = 10)
                c.add(row)
                if (i < missing.size - 1) c.add(View(this).apply { setBackgroundColor(look.line) }, FILL, 1)
            }
            col.add(c, top = 8)
            Perms.restrictedHelp(this, look)?.let { col.add(it, top = 10) }
            col.add(look.text("Each one is optional. A feature that lacks its permission is simply off, and the desktop says so.", 12.5f, look.dim), top = 8)
        }

        col.add(look.text("More", 13f, look.dim, true), top = 26)
        val more = look.row()
        more.add(look.button("Notification apps") { pickBlocked() }, 0, WRAP, 1f)
        more.add(look.button("Pause Dragline") {
            AlertDialog.Builder(this).setMessage("Pause Dragline? It disconnects and stays off until you open the app and resume.")
                .setPositiveButton("Pause") { _, _ -> startService(Intent(this, ConnectionService::class.java).setAction(ConnectionService.ACTION_PAUSE)); finish() }
                .setNegativeButton("Cancel", null).show()
        }, 0, WRAP, 1f, left = 8)
        col.add(more, top = 8)
        val id = Hub.call("op" to "identity")
        col.add(look.text("Key fingerprint ${id.optString("fingerprint")} · version ${BuildConfig.VERSION_NAME}", 12f, look.dim), top = 22)
    }

    /** Choose apps whose notifications stay on the phone. */
    private fun pickBlocked() {
        val pm = packageManager
        val apps = pm.queryIntentActivities(Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER), 0)
            .map { Pair(it.activityInfo.packageName, it.loadLabel(pm).toString()) }.distinctBy { it.first }.sortedBy { it.second.lowercase() }
        val blocked = HashSet(NotifService.blocked())
        val checked = BooleanArray(apps.size) { apps[it].first in blocked }
        AlertDialog.Builder(this).setTitle("Keep these apps' notifications on the phone")
            .setMultiChoiceItems(apps.map { it.second }.toTypedArray(), checked) { _, i, on -> if (on) blocked.add(apps[i].first) else blocked.remove(apps[i].first) }
            .setPositiveButton("Done") { _, _ -> Hub.prefs.edit().putStringSet("notif_blocked", blocked).apply() }.show()
    }
}
