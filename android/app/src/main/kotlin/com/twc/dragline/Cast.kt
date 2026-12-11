package com.twc.dragline

import android.app.Activity
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.BroadcastReceiver
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.graphics.Point
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioPlaybackCaptureConfiguration
import android.media.AudioRecord
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.SystemClock
import android.util.Log
import android.view.Display
import android.view.WindowManager
import com.twc.dragline.core.Core
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * This phone's screen, cast to a desktop. Android requires the person holding the phone
 * to approve each capture, so `screen.start` is answered only after they have.
 */
object Cast {
    class Request(val peer: String, val head: JSONObject) {
        val latch = CountDownLatch(1)
        @Volatile var resultCode = Activity.RESULT_CANCELED
        @Volatile var data: Intent? = null
    }

    @Volatile var pending: Request? = null
    @Volatile var session: Session? = null
    private val downSince = HashMap<String, Long>()

    fun onStart(peer: String, h: JSONObject) {
        if (!Hub.gate(peer, h, "screen", true, "Screen sharing")) return
        val ctx = Hub.app
        session?.let { s ->
            if (s.peer == peer) {
                // Same viewer asking again (it reconnected or changed size): no need to ask the person twice.
                s.reconfigure(h)
                Hub.reply(peer, h, s.describe())
                return
            }
            Hub.replyErr(peer, h, "denied", "This phone's screen is already being shared with another desktop"); return
        }
        if (pending != null) { Hub.replyErr(peer, h, "denied", "A screen-share request is already waiting on the phone"); return }
        val req = Request(peer, h)
        pending = req
        val name = Hub.peers.firstOrNull { it.id == peer }?.name ?: "A desktop"
        val nm = ctx.getSystemService(NotificationManager::class.java)
        ConnectionService.channels(ctx)
        val intent = Intent(ctx, CastConsentActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        val pi = PendingIntent.getActivity(ctx, 30, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        nm.notify(30, Notification.Builder(ctx, ConnectionService.CH_ALERT).setSmallIcon(R.drawable.ic_stat)
            .setContentTitle("$name wants to see this screen").setContentText("Tap to choose what to share")
            .setContentIntent(pi).setFullScreenIntent(pi, true).setAutoCancel(true).setCategory(Notification.CATEGORY_CALL)
            .setTimeoutAfter(60_000).build())
        // If we are allowed to open it ourselves (app in front, or the accessibility service is on), do.
        try { ctx.startActivity(intent) } catch (e: Exception) {}
        val answered = req.latch.await(60, TimeUnit.SECONDS)
        nm.cancel(30)
        pending = null
        val data = req.data
        if (!answered || req.resultCode != Activity.RESULT_OK || data == null) {
            Hub.replyErr(peer, h, "denied", if (answered) "Screen sharing was declined on the phone" else "Nobody approved screen sharing on the phone")
            return
        }
        val started = CountDownLatch(1)
        CastService.onReady = { s -> session = s; started.countDown() }
        CastService.args = req
        try { ctx.startForegroundService(Intent(ctx, CastService::class.java)) } catch (e: Exception) {
            Hub.replyErr(peer, h, "failed", "Android would not start the capture: ${e.message}"); return
        }
        if (!started.await(10, TimeUnit.SECONDS) || session == null) { Hub.replyErr(peer, h, "failed", "The capture did not start"); return }
        Hub.reply(peer, h, session!!.describe())
    }

    /** False when nothing is being shared with that peer. */
    fun wantKey(peer: String): Boolean {
        val s = session?.takeIf { it.peer == peer } ?: return false
        s.requestKey()
        return true
    }

    fun stop(peer: String?, tell: Boolean) {
        val s = session ?: return
        if (peer != null && s.peer != peer) return
        session = null
        s.close()
        if (tell) Hub.send(s.peer, jo("t" to "screen.info", "stopped" to true), null, Core.RELIABLE, 60)
        try { Hub.app.stopService(Intent(Hub.app, CastService::class.java)) } catch (e: Exception) {}
    }

    fun stopAll() = stop(null, true)

    /** A viewer that stays away for half a minute is not coming back for this picture. */
    fun onPeerDown(peer: String) {
        val s = session ?: return
        if (s.peer != peer) return
        Hub.main.postDelayed({
            if (session === s && Hub.peers.firstOrNull { it.id == peer }?.up != true) stop(peer, false)
        }, 30_000)
    }

    class Session(private val ctx: Context, val peer: String, private val projection: MediaProjection, head: JSONObject) {
        private val thread = HandlerThread("dragline-encode").apply { start() }
        private val handler = Handler(thread.looper)
        private var codec: MediaCodec? = null
        private var display: VirtualDisplay? = null
        private var mime = MediaFormat.MIMETYPE_VIDEO_AVC
        private var csd: ByteArray? = null
        var w = 0; private set
        var h = 0; private set
        private var maxSide = 1280
        private var fps = 30
        @Volatile private var closed = false
        private var wantAudio = false
        /** "on", or why there is no sound: "off", "needs-permission", "unsupported". */
        @Volatile var audio = "off"; private set
        private var audioThread: Thread? = null
        private val screenWatch = object : BroadcastReceiver() {
            override fun onReceive(c: Context?, i: Intent?) {
                if (closed) return
                // With the screen off there is nothing to send; say so, so the viewer
                // does not take the silence for a dead connection.
                Hub.send(peer, jo("t" to "screen.info", "off" to (i?.action == Intent.ACTION_SCREEN_OFF)), null, Core.RELIABLE, 30)
                if (i?.action == Intent.ACTION_SCREEN_ON) requestKey()
            }
        }
        private var lastKey = 0L
        private var lastSize = Point()

        private val displayListener = object : DisplayManager.DisplayListener {
            override fun onDisplayAdded(id: Int) {}
            override fun onDisplayRemoved(id: Int) {}
            override fun onDisplayChanged(id: Int) {
                if (id != Display.DEFAULT_DISPLAY || closed) return
                val now = realSize()
                if (now != lastSize) {
                    // Rotated: a new encoder at the new shape, and tell the viewer.
                    try { startEncoder() } catch (e: Exception) { Log.w(Hub.TAG, "re-encode: $e") }
                    Hub.send(peer, jo("t" to "screen.info", "w" to w, "h" to h), null, Core.RELIABLE, 30)
                }
            }
        }

        init {
            read(head)
            projection.registerCallback(object : MediaProjection.Callback() {
                override fun onStop() { if (!closed) Hub.io.execute { stop(peer, true) } }
            }, handler)
            startEncoder()
            ctx.getSystemService(DisplayManager::class.java).registerDisplayListener(displayListener, handler)
            ctx.registerReceiver(screenWatch, IntentFilter().apply { addAction(Intent.ACTION_SCREEN_OFF); addAction(Intent.ACTION_SCREEN_ON) })
            wantAudio = head.optBoolean("audio")
            startAudio()
        }

        /** What apps are playing (media and games; not calls), as Opus, alongside the picture. */
        private fun startAudio() {
            if (!wantAudio) return
            if (Build.VERSION.SDK_INT < 29) { audio = "unsupported"; return }
            if (ctx.checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) { audio = "needs-permission"; return }
            try {
                val cfg = AudioPlaybackCaptureConfiguration.Builder(projection)
                    .addMatchingUsage(AudioAttributes.USAGE_MEDIA).addMatchingUsage(AudioAttributes.USAGE_GAME).addMatchingUsage(AudioAttributes.USAGE_UNKNOWN).build()
                val rate = 48000
                val frame = 960 * 2 * 2 // 20 ms of 16-bit stereo
                val fmt = AudioFormat.Builder().setEncoding(AudioFormat.ENCODING_PCM_16BIT).setSampleRate(rate).setChannelMask(AudioFormat.CHANNEL_IN_STEREO).build()
                val min = AudioRecord.getMinBufferSize(rate, AudioFormat.CHANNEL_IN_STEREO, AudioFormat.ENCODING_PCM_16BIT)
                val rec = AudioRecord.Builder().setAudioFormat(fmt).setBufferSizeInBytes(maxOf(min, frame * 4)).setAudioPlaybackCaptureConfig(cfg).build()
                val mf = MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_OPUS, rate, 2)
                mf.setInteger(MediaFormat.KEY_BIT_RATE, 96_000)
                mf.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, frame)
                val enc = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_AUDIO_OPUS)
                enc.configure(mf, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                enc.start()
                rec.startRecording()
                audio = "on"
                audioThread = Thread({
                    val pcm = ByteArray(frame)
                    val info = MediaCodec.BufferInfo()
                    var pts = 0L
                    var quiet = 0
                    try {
                        while (!closed) {
                            var n = 0
                            while (n < frame && !closed) { val r = rec.read(pcm, n, frame - n); if (r <= 0) break; n += r }
                            if (n < frame) break
                            // Nothing playing is all zeroes: after half a second of that, send nothing.
                            quiet = if (pcm.all { it == 0.toByte() }) quiet + 1 else 0
                            if (quiet > 25) { pts += 20_000; continue }
                            val i = enc.dequeueInputBuffer(10_000)
                            if (i >= 0) { enc.getInputBuffer(i)?.apply { clear(); put(pcm) }; enc.queueInputBuffer(i, 0, frame, pts, 0) }
                            pts += 20_000
                            while (true) {
                                val o = enc.dequeueOutputBuffer(info, 0)
                                if (o < 0) break
                                val buf = enc.getOutputBuffer(o)
                                if (buf != null && info.size > 0 && info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG == 0) {
                                    val d = ByteArray(info.size)
                                    buf.position(info.offset); buf.get(d)
                                    Hub.send(peer, jo("t" to "a", "ts" to info.presentationTimeUs), d, Core.MEDIA)
                                }
                                enc.releaseOutputBuffer(o, false)
                            }
                        }
                    } catch (e: Exception) { Log.w(Hub.TAG, "audio: $e") }
                    try { rec.stop() } catch (e: Exception) {}
                    rec.release()
                    try { enc.stop() } catch (e: Exception) {}
                    enc.release()
                }, "dragline-audio").apply { start() }
            } catch (e: Exception) {
                Log.w(Hub.TAG, "audio capture: $e")
                audio = "unsupported"
            }
        }

        private fun read(head: JSONObject) {
            maxSide = head.optInt("max", 1280).coerceIn(320, 2560)
            fps = head.optInt("fps", 30).coerceIn(5, 60)
            val codecs = head.optJSONArray("codecs") ?: JSONArray(listOf("avc"))
            mime = MediaFormat.MIMETYPE_VIDEO_AVC
            for (i in 0 until codecs.length()) {
                val c = codecs.optString(i)
                if (c == "avc") { mime = MediaFormat.MIMETYPE_VIDEO_AVC; break }
                if (c == "vp8") { mime = MediaFormat.MIMETYPE_VIDEO_VP8; break }
            }
        }

        fun reconfigure(head: JSONObject) {
            val (oldMax, oldMime) = Pair(maxSide, mime)
            read(head)
            handler.post { if (!closed) { if (maxSide != oldMax || mime != oldMime) try { startEncoder() } catch (e: Exception) {} else requestKey() } }
        }

        fun describe() = jo("w" to w, "h" to h, "codec" to (if (mime == MediaFormat.MIMETYPE_VIDEO_VP8) "vp8" else "avc"), "outputs" to JSONArray(), "audio" to audio)

        private fun realSize(): Point {
            val p = Point()
            @Suppress("DEPRECATION")
            (ctx.getSystemService(Context.WINDOW_SERVICE) as WindowManager).defaultDisplay.getRealSize(p)
            return p
        }

        @Synchronized
        private fun startEncoder() {
            val size = realSize()
            lastSize = size
            val scale = minOf(1f, maxSide.toFloat() / maxOf(size.x, size.y))
            // Encoders want even dimensions; many want multiples of 16 for the width.
            w = ((size.x * scale).toInt() / 16 * 16).coerceAtLeast(160)
            h = ((size.y * scale).toInt() / 2 * 2).coerceAtLeast(160)
            val old = codec
            codec = null; csd = null
            try { old?.stop() } catch (e: Exception) {}
            try { old?.release() } catch (e: Exception) {}

            val fmt = MediaFormat.createVideoFormat(mime, w, h)
            fmt.setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
            fmt.setInteger(MediaFormat.KEY_BIT_RATE, 4_000_000)
            fmt.setInteger(MediaFormat.KEY_FRAME_RATE, fps)
            fmt.setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 5)
            // A still screen produces no frames; repeat the last one so a viewer that joins late or lost data gets a picture.
            fmt.setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, 250_000L)
            fmt.setInteger(MediaFormat.KEY_BITRATE_MODE, MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_VBR)
            val c = MediaCodec.createEncoderByType(mime)
            c.setCallback(object : MediaCodec.Callback() {
                override fun onInputBufferAvailable(mc: MediaCodec, index: Int) {}
                override fun onOutputBufferAvailable(mc: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
                    try {
                        val buf = mc.getOutputBuffer(index)
                        if (buf != null && info.size > 0) {
                            val data = ByteArray(info.size)
                            buf.position(info.offset); buf.get(data)
                            if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) csd = data
                            else frame(data, info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0, info.presentationTimeUs)
                        }
                        mc.releaseOutputBuffer(index, false)
                    } catch (e: Exception) {}
                }
                override fun onError(mc: MediaCodec, e: MediaCodec.CodecException) { Log.w(Hub.TAG, "encoder: $e") }
                override fun onOutputFormatChanged(mc: MediaCodec, format: MediaFormat) {}
            }, handler)
            c.configure(fmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            val surface = c.createInputSurface()
            c.start()
            codec = c
            val dpi = ctx.resources.displayMetrics.densityDpi
            val d = display
            if (d == null) display = projection.createVirtualDisplay("dragline", w, h, dpi, DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, surface, null, handler)
            else { d.resize(w, h, dpi); d.surface = surface }
        }

        private fun frame(data: ByteArray, key: Boolean, ts: Long) {
            if (closed) return
            // Parameter sets travel with every keyframe, so a viewer can start from any of them.
            val c = csd
            val out = if (key && c != null) c + data else data
            val r = Hub.send(peer, jo("t" to "v", "k" to key, "ts" to ts), out, Core.MEDIA)
            // A dropped frame breaks every frame after it until the next keyframe: ask for one.
            if (r == 2) requestKey()
        }

        fun requestKey() {
            val now = SystemClock.elapsedRealtime()
            if (now - lastKey < 500) return
            lastKey = now
            try { codec?.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0) }) } catch (e: Exception) {}
        }

        fun close() {
            if (closed) return
            closed = true
            try { ctx.getSystemService(DisplayManager::class.java).unregisterDisplayListener(displayListener) } catch (e: Exception) {}
            try { ctx.unregisterReceiver(screenWatch) } catch (e: Exception) {}
            try { display?.release() } catch (e: Exception) {}
            try { codec?.stop() } catch (e: Exception) {}
            try { codec?.release() } catch (e: Exception) {}
            try { projection.stop() } catch (e: Exception) {}
            thread.quitSafely()
        }
    }
}

/** Shows Android's own "share your screen?" dialog and passes the answer on. */
class CastConsentActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (Cast.pending == null) { finish(); return }
        if (savedInstanceState == null) {
            // Android files "record what apps are playing" under the microphone
            // permission. Ask once, before the capture prompt; sharing goes ahead
            // without sound if it is refused.
            val wantsSound = Cast.pending?.head?.optBoolean("audio") == true && Build.VERSION.SDK_INT >= 29
            if (wantsSound && checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED && !getPreferences(MODE_PRIVATE).getBoolean("asked_audio", false)) {
                getPreferences(MODE_PRIVATE).edit().putBoolean("asked_audio", true).apply()
                requestPermissions(arrayOf(android.Manifest.permission.RECORD_AUDIO), 2)
            } else capture()
        }
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) = capture()

    private fun capture() {
        val mpm = getSystemService(MediaProjectionManager::class.java)
        try { startActivityForResult(mpm.createScreenCaptureIntent(), 1) } catch (e: Exception) { answer(RESULT_CANCELED, null) }
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) { answer(resultCode, data) }

    private fun answer(code: Int, data: Intent?) {
        Cast.pending?.let { it.resultCode = code; it.data = data; it.latch.countDown() }
        finish()
    }
}

/** Android only lets a foreground service of type mediaProjection hold a screen capture. */
class CastService : Service() {
    companion object {
        @Volatile var args: Cast.Request? = null
        @Volatile var onReady: ((Cast.Session?) -> Unit)? = null
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == "stop") { Hub.io.execute { Cast.stopAll() }; return START_NOT_STICKY }
        ConnectionService.channels(this)
        val stop = PendingIntent.getService(this, 31, Intent(this, CastService::class.java).setAction("stop"), PendingIntent.FLAG_IMMUTABLE)
        val a = args
        val name = Hub.peers.firstOrNull { it.id == a?.peer }?.name ?: "a desktop"
        val n = Notification.Builder(this, ConnectionService.CH_STATUS).setSmallIcon(R.drawable.ic_stat)
            .setContentTitle("Sharing this screen with $name").setContentText("Tap Stop to end it").setOngoing(true)
            .addAction(Notification.Action.Builder(null, "Stop", stop).build()).build()
        try {
            if (Build.VERSION.SDK_INT >= 29) startForeground(3, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION) else startForeground(3, n)
        } catch (e: Exception) {
            Log.w(Hub.TAG, "cast foreground: $e"); onReady?.invoke(null); stopSelf(); return START_NOT_STICKY
        }
        args = null
        val data = a?.data
        if (a == null || data == null) { onReady?.invoke(null); stopSelf(); return START_NOT_STICKY }
        try {
            val projection = getSystemService(MediaProjectionManager::class.java).getMediaProjection(a.resultCode, data)
            onReady?.invoke(Cast.Session(applicationContext, a.peer, projection, a.head))
        } catch (e: Exception) {
            Log.e(Hub.TAG, "cast start", e)
            onReady?.invoke(null); stopSelf()
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() { stopForeground(STOP_FOREGROUND_REMOVE); super.onDestroy() }
}
