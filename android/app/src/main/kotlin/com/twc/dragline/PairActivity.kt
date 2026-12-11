package com.twc.dragline

import android.app.Activity
import android.content.Context
import android.net.wifi.WifiManager
import android.os.Bundle
import android.text.InputType
import android.view.View
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import org.json.JSONObject

/** Pairing: pick the desktop (found on the network, or typed), type the code it shows. */
class PairActivity : Activity() {
    private lateinit var look: Look
    private lateinit var found: LinearLayout
    private lateinit var host: EditText
    private lateinit var code: EditText
    private lateinit var error: TextView
    private lateinit var go: TextView
    private var lock: WifiManager.MulticastLock? = null
    private var busy = false
    private var lastFound = ""
    private val tick = object : Runnable { override fun run() { refresh(); Hub.main.postDelayed(this, 2000) } }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Hub.init(this)
        look = Look(this)
        ConnectionService.ensure(this)
        val col = page(look, "Pair a desktop", "On the computer, run “dragline pair”. It shows a code for two minutes.")

        col.add(look.text("On this network", 13f, look.dim, true), top = 22)
        found = look.column()
        col.add(found, top = 6)

        fun field(hint: String, type: Int) = EditText(this).apply {
            this.hint = hint; inputType = type; textSize = 16f; setTextColor(look.ink); setHintTextColor(look.dim)
            background = look.round(look.card, 10f, look.line); setPadding(look.dp(14), look.dp(12), look.dp(14), look.dp(12)); setSingleLine()
        }
        col.add(look.text("Or its address", 13f, look.dim, true), top = 20)
        host = field("192.168.1.20, a Tailscale name, host:port…", InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI)
        col.add(host, top = 6)
        col.add(look.text("Code", 13f, look.dim, true), top = 16)
        code = field("1234-5678", InputType.TYPE_CLASS_PHONE)
        code.letterSpacing = 0.12f
        // Only the eight digits matter. The hyphen is put in as they are typed, so
        // nobody has to wonder whether to type it.
        code.addTextChangedListener(object : android.text.TextWatcher {
            var busy = false
            override fun beforeTextChanged(s: CharSequence?, a: Int, b: Int, c: Int) {}
            override fun onTextChanged(s: CharSequence?, a: Int, b: Int, c: Int) {}
            override fun afterTextChanged(e: android.text.Editable) {
                if (busy) return
                val d = e.filter { it.isDigit() }.take(8).toString()
                val want = if (d.length > 4) d.substring(0, 4) + "-" + d.substring(4) else d
                if (want != e.toString()) { busy = true; e.replace(0, e.length, want); busy = false }
            }
        })
        col.add(code, top = 6)
        error = look.text("", 14f, look.bad).apply { visibility = View.GONE }
        col.add(error, top = 12)
        go = look.button("Pair", true) { pair() }
        col.add(go, top = 16)
        col.add(look.text("The code proves both devices are yours: nobody on the network can pair without it, and a wrong guess voids it.", 12.5f, look.dim), top = 14)
    }

    override fun onStart() {
        super.onStart()
        try {
            lock = (applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager).createMulticastLock("dragline-pair").apply { setReferenceCounted(false); acquire() }
        } catch (e: Exception) {}
        tick.run()
    }

    override fun onStop() {
        Hub.main.removeCallbacks(tick)
        try { lock?.release() } catch (e: Exception) {}
        super.onStop()
    }

    private fun refresh() {
        Hub.io.execute {
            val arr = Hub.call("op" to "discovered").optJSONArray("found")
            val list = ArrayList<JSONObject>()
            if (arr != null) for (i in 0 until arr.length()) arr.getJSONObject(i).let { if (it.optString("kind") == "desktop") list += it }
            list.sortBy { it.optString("name") }
            val sig = list.joinToString("|") { it.toString() }
            if (sig == lastFound) return@execute
            lastFound = sig
            runOnUiThread {
                found.removeAllViews()
                if (list.isEmpty()) found.add(look.text("Looking… A desktop on the same Wi-Fi shows up here by itself. Over Tailscale or another network, type its address below.", 14f, look.dim))
                for (d in list) {
                    val row = look.row().apply {
                        background = look.round(look.card, 12f, look.line); setPadding(look.dp(14), look.dp(12), look.dp(14), look.dp(12))
                        setOnClickListener {
                            host.setText(d.optString("addr"))
                            // Its other addresses (Tailscale, IPv6) are tried too if this one does not answer.
                            val more = d.optJSONArray("addrs")
                            alternates = d.optString("addr") to (0 until (more?.length() ?: 0)).map { more!!.getString(it) }
                            code.requestFocus()
                        }
                    }
                    val texts = look.column()
                    texts.add(look.text(d.optString("name"), 16f, look.ink, true))
                    texts.add(look.text(d.optString("addr"), 12.5f, look.dim), top = 2)
                    row.add(texts, 0, WRAP, 1f)
                    when {
                        d.optBoolean("paired") -> row.add(look.badge("Paired", look.dim), WRAP)
                        d.optBoolean("pairing") -> row.add(look.badge("Showing a code", look.accent), WRAP)
                    }
                    found.add(row, top = 6)
                }
            }
        }
    }

    private var alternates: Pair<String, List<String>>? = null

    private fun fail(msg: String) { error.text = msg; error.visibility = View.VISIBLE }

    private fun pair() {
        if (busy) return
        val h = host.text.toString().trim()
        val c = code.text.toString().trim()
        if (h.isEmpty()) return fail("Choose a desktop above or type its address.")
        if (c.count { it.isDigit() } != 8) return fail("The code is eight digits, shown on the computer.")
        if (!Hub.started) return fail("Dragline is paused. Resume it first.")
        busy = true; error.visibility = View.GONE; go.text = "Pairing…"; go.alpha = 0.6f
        Hub.io.execute {
            val hosts = if (alternates?.first == h) (listOf(h) + alternates!!.second).joinToString(",") else h
            val r = Hub.call("op" to "pair", "host" to hosts, "code" to c)
            runOnUiThread {
                busy = false; go.text = "Pair"; go.alpha = 1f
                val err = r.optString("err", "")
                if (err.isEmpty()) { Hub.refreshPeers(); finish(); return@runOnUiThread }
                fail(when {
                    err.contains("wrong code", true) || err.contains("expired", true) -> "That code was not accepted. A code works once: get a new one on the computer and try again."
                    err.contains("not accepting", true) -> "That computer is not showing a pairing code right now. Run “dragline pair” on it."
                    err.contains("could not connect", true) ->
                        "This phone could not open a connection to the computer. " + err.substringAfter("could not connect").trim() +
                            "\nIf a VPN is on, try the computer's Tailscale name or address instead."
                    else -> "Pairing did not finish: $err"
                })
            }
        }
    }
}
