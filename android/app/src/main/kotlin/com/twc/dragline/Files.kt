package com.twc.dragline

import android.app.Activity
import android.app.AlertDialog
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.database.Cursor
import android.database.MatrixCursor
import android.media.MediaScannerConnection
import android.net.Uri
import android.os.Bundle
import android.os.Environment
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import android.text.format.DateUtils
import android.text.format.Formatter
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.webkit.MimeTypeMap
import android.widget.BaseAdapter
import android.widget.LinearLayout
import android.widget.ListView
import android.widget.TextView
import android.widget.Toast
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.ConcurrentHashMap

/** File transfers, and what this phone shares with the desktop. */
object Files {
    class Xfer(val id: Long, val name: String, val down: Boolean, val local: File, val temp: Boolean) {
        @Volatile var done = 0L
        @Volatile var total = 0L
        @Volatile var state = "run"
        @Volatile var detail = ""
    }

    val xfers = ConcurrentHashMap<Long, Xfer>()

    /** Tells the core which folders the desktop may browse: the shared storage, once Android allows it. */
    fun applyRoots() {
        val roots = JSONArray()
        if (Perms.files(Hub.app)) roots.put(jo("name" to "Phone", "path" to Environment.getExternalStorageDirectory().absolutePath, "writable" to true))
        Hub.call("op" to "fs.roots", "roots" to roots)
    }

    fun downloadDir(): File {
        val d = if (Perms.files(Hub.app)) File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), "Dragline")
        else File(Hub.app.getExternalFilesDir(null) ?: Hub.app.filesDir, "Downloads")
        d.mkdirs()
        return d
    }

    private fun unique(dir: File, name: String): File {
        var f = File(dir, name)
        val dot = name.lastIndexOf('.')
        val (stem, ext) = if (dot > 0) Pair(name.substring(0, dot), name.substring(dot)) else Pair(name, "")
        var n = 1
        while (f.exists()) f = File(dir, "$stem (${n++})$ext")
        return f
    }

    fun download(peer: String, remote: String): Long {
        val name = remote.substringAfterLast('/').ifEmpty { "file" }
        val local = unique(downloadDir(), name)
        val r = Hub.call("op" to "download", "peer" to peer, "remote" to remote, "local" to local.absolutePath)
        val id = r.optLong("id", -1)
        if (id > 0) { xfers[id] = Xfer(id, name, true, local, false); notifyXfer() }
        return id
    }

    /** The desktop folder that things shared from the phone land in: a writable root, preferably its downloads. */
    fun inbox(peer: String): String? {
        val r = Hub.request(peer, jo("t" to "fs.list", "path" to "/"), null, 10_000) ?: return null
        val e = r.head.optJSONArray("entries") ?: return null
        val names = (0 until e.length()).map { e.getJSONObject(it) }.filter { !it.optBoolean("ro") }.map { it.optString("name") }
        val pick = names.firstOrNull { it.equals("Dragline", true) } ?: names.firstOrNull { it.contains("download", true) } ?: names.firstOrNull() ?: return null
        return "/$pick"
    }

    fun uploadUris(ctx: Context, peer: String, remoteDir: String?, uris: List<Uri>) {
        val app = ctx.applicationContext
        Hub.io.execute {
            val dir = remoteDir ?: inbox(peer)
            if (dir == null) { toast("The desktop shares no folder this phone can write to"); return@execute }
            for (uri in uris) {
                try {
                    var name = "file"
                    app.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { if (it.moveToFirst()) it.getString(0)?.let { n -> name = n } }
                    if (uri.scheme == "file") name = uri.lastPathSegment ?: name
                    name = name.replace('/', '_')
                    // Copy out of the other app first: its permission to the content ends when the share sheet closes.
                    val tmpDir = File(app.cacheDir, "up/${System.nanoTime()}").apply { mkdirs() }
                    val tmp = File(tmpDir, name)
                    app.contentResolver.openInputStream(uri)?.use { inp -> tmp.outputStream().use { inp.copyTo(it, 1 shl 16) } } ?: throw Exception("cannot read")
                    val r = Hub.call("op" to "upload", "peer" to peer, "remote" to "${dir.trimEnd('/')}/$name", "local" to tmp.absolutePath)
                    val id = r.optLong("id", -1)
                    if (id > 0) { xfers[id] = Xfer(id, name, false, tmp, true).apply { total = tmp.length() }; notifyXfer() }
                    else { tmp.delete(); toast(r.optString("err", "Could not start the upload")) }
                } catch (e: Exception) { toast("Could not read ${uri.lastPathSegment}") }
            }
        }
    }

    private fun toast(s: String) = Hub.main.post { Toast.makeText(Hub.app, s, Toast.LENGTH_LONG).show() }

    fun onXfer(e: JSONObject) {
        val x = xfers[e.optLong("id")] ?: return
        x.state = e.optString("state"); x.done = e.optLong("done", x.done); x.total = e.optLong("total", x.total); x.detail = e.optString("detail")
        if (x.state != "run") {
            if (x.temp) { x.local.delete(); x.local.parentFile?.delete() }
            if (x.state == "done" && x.down) MediaScannerConnection.scanFile(Hub.app, arrayOf(x.local.absolutePath), null, null)
        }
        notifyXfer(x)
    }

    private var lastNotify = 0L
    private fun notifyXfer(finished: Xfer? = null) {
        val ctx = Hub.app
        val nm = ctx.getSystemService(NotificationManager::class.java)
        ConnectionService.channels(ctx)
        val running = xfers.values.filter { it.state == "run" }
        if (finished != null && finished.state != "run") {
            val ok = finished.state == "done"
            val b = Notification.Builder(ctx, ConnectionService.CH_XFER).setSmallIcon(R.drawable.ic_stat).setAutoCancel(true)
                .setContentTitle(if (ok) (if (finished.down) "Downloaded ${finished.name}" else "Sent ${finished.name}") else "${finished.name} failed")
                .setContentText(if (ok) (if (finished.down) "Tap to open" else "It is on the desktop now") else finished.detail)
            if (ok && finished.down) openIntent(ctx, finished.local)?.let { b.setContentIntent(PendingIntent.getActivity(ctx, finished.id.toInt(), it, PendingIntent.FLAG_IMMUTABLE)) }
            nm.notify(1000 + (finished.id % 1000).toInt(), b.build())
        }
        if (running.isEmpty()) { nm.cancel(20); return }
        val now = android.os.SystemClock.elapsedRealtime()
        if (finished != null && finished.state == "run" && now - lastNotify < 500) return
        lastNotify = now
        val done = running.sumOf { it.done }; val total = running.sumOf { it.total }
        nm.notify(20, Notification.Builder(ctx, ConnectionService.CH_XFER).setSmallIcon(R.drawable.ic_stat).setOngoing(true).setOnlyAlertOnce(true)
            .setContentTitle(if (running.size == 1) running[0].name else "${running.size} files")
            .setContentText(if (total > 0) "${Formatter.formatShortFileSize(ctx, done)} of ${Formatter.formatShortFileSize(ctx, total)}" else "Starting…")
            .setProgress(1000, if (total > 0) (done * 1000 / total).toInt() else 0, total <= 0).build())
    }

    fun mimeOf(name: String): String = MimeTypeMap.getSingleton().getMimeTypeFromExtension(name.substringAfterLast('.', "").lowercase()) ?: "application/octet-stream"

    fun openIntent(ctx: Context, f: File): Intent? {
        val uri = Uri.Builder().scheme("content").authority("${ctx.packageName}.files").appendPath(f.absolutePath).build()
        return Intent(Intent.ACTION_VIEW).setDataAndType(uri, mimeOf(f.name)).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
    }
}

/** Lets other apps open files Dragline downloaded, and nothing else. */
class FileShareProvider : ContentProvider() {
    private fun file(uri: Uri): File? {
        val ctx = context ?: return null
        Hub.init(ctx)
        val f = File(uri.lastPathSegment ?: return null).canonicalFile
        val allowed = listOf(File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), "Dragline"),
            File(ctx.getExternalFilesDir(null) ?: ctx.filesDir, "Downloads"))
        return if (allowed.any { f.path.startsWith(it.canonicalPath + File.separator) } && f.isFile) f else null
    }
    override fun onCreate() = true
    override fun getType(uri: Uri): String? = file(uri)?.let { Files.mimeOf(it.name) }
    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor? = file(uri)?.let { ParcelFileDescriptor.open(it, ParcelFileDescriptor.MODE_READ_ONLY) } ?: throw java.io.FileNotFoundException()
    override fun query(uri: Uri, projection: Array<out String>?, selection: String?, selectionArgs: Array<out String>?, sortOrder: String?): Cursor? {
        val f = file(uri) ?: return null
        val cols = projection ?: arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)
        return MatrixCursor(cols).apply { addRow(cols.map { if (it == OpenableColumns.DISPLAY_NAME) f.name else if (it == OpenableColumns.SIZE) f.length() else null }) }
    }
    override fun insert(uri: Uri, values: ContentValues?): Uri? = null
    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?) = 0
    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?) = 0
}

/** Browses the desktop's shared folders. */
class FilesActivity : Activity() {
    private lateinit var look: Look
    private lateinit var peer: String
    private var path = "/"
    private var writable = false
    private var entries: List<JSONObject> = emptyList()
    private lateinit var pathView: TextView
    private lateinit var note: TextView
    private lateinit var xferView: TextView
    private lateinit var list: ListView
    private lateinit var uploadBtn: TextView
    private val adapter = Rows()
    private val uiListener: (String, JSONObject?) -> Unit = { topic, _ -> if (topic == "xfer") showXfers() else if (topic == "peers" && entries.isEmpty()) load(path) }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Hub.init(this)
        look = Look(this)
        peer = intent.getStringExtra("peer") ?: run { finish(); return }
        window.statusBarColor = look.bg; window.navigationBarColor = look.bg
        val col = look.column().apply { setBackgroundColor(look.bg); fitsSystemWindows = true; setPadding(look.dp(14), look.dp(12), look.dp(14), 0) }
        val name = Hub.peers.firstOrNull { it.id == peer }?.name ?: "Desktop"
        col.add(look.text("Files on $name", 22f, look.ink, true))
        pathView = look.text("/", 13f, look.dim)
        col.add(pathView, top = 2)
        val bar = look.row()
        bar.add(look.button("Up") { up() }, WRAP)
        uploadBtn = look.button("Upload here") { pick() }
        bar.add(uploadBtn, WRAP, left = 8)
        bar.add(look.button("New folder") { newFolder() }, WRAP, left = 8)
        col.add(bar, top = 10)
        xferView = look.text("", 13f, look.accent).apply { visibility = View.GONE }
        col.add(xferView, top = 8)
        note = look.text("", 14f, look.dim).apply { visibility = View.GONE; setPadding(0, look.dp(24), 0, 0) }
        col.add(note)
        list = ListView(this).apply { divider = null; adapter = this@FilesActivity.adapter }
        list.setOnItemClickListener { _, _, i, _ -> tap(entries[i]) }
        list.setOnItemLongClickListener { _, _, i, _ -> more(entries[i]); true }
        col.add(list, FILL, 0, 1f, top = 8)
        setContentView(col)
        load("/")
    }

    override fun onStart() { super.onStart(); Hub.listeners += uiListener; showXfers() }
    override fun onStop() { Hub.listeners -= uiListener; super.onStop() }

    @Deprecated("Deprecated in Java")
    override fun onBackPressed() { if (path.trim('/').isEmpty()) super.onBackPressed() else up() }

    private fun up() {
        if (path.trim('/').isEmpty()) { finish(); return }
        load("/" + path.trim('/').substringBeforeLast('/', ""))
    }

    private fun load(p: String) {
        note.visibility = View.VISIBLE; note.text = "Loading…"
        Hub.io.execute {
            val r = Hub.request(peer, jo("t" to "fs.list", "path" to p), null, 15_000)
            runOnUiThread {
                if (r == null) { note.text = "The desktop is not answering. This will work again when it reconnects."; return@runOnUiThread }
                if (r.err != null) { note.text = r.detail; return@runOnUiThread }
                path = r.head.optString("path", p)
                writable = r.head.optBoolean("writable")
                val arr = r.head.optJSONArray("entries") ?: JSONArray()
                entries = (0 until arr.length()).map { arr.getJSONObject(it) }
                    .sortedWith(compareBy<JSONObject> { !it.optBoolean("dir") }.thenBy { it.optString("name").lowercase() })
                pathView.text = path
                uploadBtn.alpha = if (writable) 1f else 0.4f
                note.visibility = if (entries.isEmpty()) View.VISIBLE else View.GONE
                note.text = if (path == "/") "The desktop is not sharing any folders." else "This folder is empty."
                adapter.notifyDataSetChanged()
                list.setSelection(0)
            }
        }
    }

    private fun child(e: JSONObject) = (if (path == "/") "" else path.trimEnd('/')) + "/" + e.optString("name")

    private fun tap(e: JSONObject) {
        if (e.optBoolean("dir")) load(child(e))
        else {
            if (Files.download(peer, child(e)) > 0) Toast.makeText(this, "Downloading ${e.optString("name")}", Toast.LENGTH_SHORT).show()
            else Toast.makeText(this, "Could not start the download", Toast.LENGTH_SHORT).show()
        }
    }

    private fun more(e: JSONObject) {
        val items = ArrayList<String>()
        if (!e.optBoolean("dir")) items += "Download"
        if (writable) { items += "Rename"; items += "Delete" }
        if (items.isEmpty()) return
        AlertDialog.Builder(this).setTitle(e.optString("name")).setItems(items.toTypedArray()) { _, i ->
            when (items[i]) {
                "Download" -> tap(e)
                "Delete" -> AlertDialog.Builder(this).setMessage("Delete ${e.optString("name")} from the desktop? This cannot be undone.")
                    .setPositiveButton("Delete") { _, _ -> op(jo("t" to "fs.remove", "path" to child(e))) }.setNegativeButton("Cancel", null).show()
                "Rename" -> ask("New name", e.optString("name")) { n -> op(jo("t" to "fs.rename", "path" to child(e), "to" to (if (path == "/") "" else path.trimEnd('/')) + "/" + n)) }
            }
        }.show()
    }

    private fun ask(title: String, initial: String, done: (String) -> Unit) {
        val edit = android.widget.EditText(this).apply { setText(initial); setSingleLine(); setSelection(initial.length) }
        val wrap = android.widget.FrameLayout(this).apply { setPadding(look.dp(20), look.dp(8), look.dp(20), 0); addView(edit) }
        AlertDialog.Builder(this).setTitle(title).setView(wrap).setPositiveButton("OK") { _, _ ->
            val v = edit.text.toString().trim()
            if (v.isNotEmpty() && !v.contains('/')) done(v)
        }.setNegativeButton("Cancel", null).show()
    }

    private fun newFolder() {
        if (!writable) { Toast.makeText(this, "This folder is read-only", Toast.LENGTH_SHORT).show(); return }
        ask("New folder", "") { n -> op(jo("t" to "fs.mkdir", "path" to (if (path == "/") "" else path.trimEnd('/')) + "/" + n)) }
    }

    private fun op(req: JSONObject) {
        Hub.io.execute {
            val r = Hub.request(peer, req, null, 15_000)
            runOnUiThread {
                if (r == null) Toast.makeText(this, "The desktop did not answer", Toast.LENGTH_SHORT).show()
                else if (r.err != null) Toast.makeText(this, r.detail, Toast.LENGTH_LONG).show()
                load(path)
            }
        }
    }

    private fun pick() {
        if (!writable) { Toast.makeText(this, if (path == "/") "Open a folder first" else "This folder is read-only", Toast.LENGTH_SHORT).show(); return }
        val i = Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("*/*").putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
        try { startActivityForResult(i, 1) } catch (e: Exception) { Toast.makeText(this, "No file picker on this phone", Toast.LENGTH_SHORT).show() }
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        if (requestCode != 1 || resultCode != RESULT_OK || data == null) return
        val uris = ArrayList<Uri>()
        data.data?.let { uris += it }
        data.clipData?.let { c -> for (i in 0 until c.itemCount) c.getItemAt(i).uri?.let { if (it !in uris) uris += it } }
        if (uris.isNotEmpty()) Files.uploadUris(this, peer, path, uris)
    }

    private var hadRunning = false
    private fun showXfers() {
        val running = Files.xfers.values.filter { it.state == "run" }
        xferView.visibility = if (running.isEmpty()) View.GONE else View.VISIBLE
        xferView.text = running.joinToString("\n") { x ->
            val pct = if (x.total > 0) " ${x.done * 100 / x.total}%" else ""
            (if (x.down) "↓ " else "↑ ") + x.name + pct
        }
        // An upload into the folder on show just finished: list it.
        if (hadRunning && running.isEmpty()) load(path)
        hadRunning = running.isNotEmpty()
    }

    inner class Rows : BaseAdapter() {
        override fun getCount() = entries.size
        override fun getItem(i: Int) = entries[i]
        override fun getItemId(i: Int) = i.toLong()
        override fun getView(i: Int, convert: View?, parent: ViewGroup): View {
            val row = (convert as? LinearLayout) ?: look.column().apply {
                setPadding(look.dp(4), look.dp(10), look.dp(4), look.dp(10))
                addView(look.text("", 16f)); addView(look.text("", 12.5f, look.dim))
            }
            val e = entries[i]
            val dir = e.optBoolean("dir")
            (row.getChildAt(0) as TextView).text = (if (dir) "▸ " else "") + e.optString("name")
            val mt = e.optLong("mtime")
            val whenText = if (mt > 0) DateUtils.getRelativeTimeSpanString(mt * 1000, System.currentTimeMillis(), DateUtils.MINUTE_IN_MILLIS) else ""
            (row.getChildAt(1) as TextView).text = when {
                e.optBoolean("root") -> if (e.optBoolean("ro")) "Shared folder · read-only" else "Shared folder"
                dir -> "Folder" + (if (mt > 0) " · $whenText" else "")
                else -> Formatter.formatShortFileSize(this@FilesActivity, e.optLong("size")) + (if (mt > 0) " · $whenText" else "")
            }
            row.gravity = Gravity.CENTER_VERTICAL
            return row
        }
    }
}
