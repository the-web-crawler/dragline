package com.twc.dragline

import android.app.AlarmManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log

/**
 * Keeps the core alive and tells it everything Android knows about the network and the
 * device's state, so a dead path is replaced in seconds rather than discovered by timeout.
 */
class ConnectionService : Service() {
    companion object {
        const val CH_STATUS = "status"
        const val CH_ALERT = "alerts"
        const val CH_XFER = "transfers"
        const val ACTION_PAUSE = "com.twc.dragline.PAUSE"
        const val ACTION_WAKE = "com.twc.dragline.WAKE"
        private const val WAKE_EVERY_MS = 10 * 60 * 1000L
        @Volatile var instance: ConnectionService? = null

        fun ensure(ctx: Context) {
            Hub.init(ctx)
            if (Hub.paused) return
            try { ctx.startForegroundService(Intent(ctx, ConnectionService::class.java)) } catch (e: Exception) { Log.w(Hub.TAG, "cannot start service: $e") }
        }

        fun refresh() { instance?.let { s -> Hub.main.post { s.update() } } }

        fun channels(ctx: Context) {
            val nm = ctx.getSystemService(NotificationManager::class.java)
            nm.createNotificationChannel(NotificationChannel(CH_STATUS, "Connection", NotificationManager.IMPORTANCE_LOW).apply { setShowBadge(false) })
            nm.createNotificationChannel(NotificationChannel(CH_ALERT, "Requests from the desktop", NotificationManager.IMPORTANCE_HIGH))
            nm.createNotificationChannel(NotificationChannel(CH_XFER, "File transfers", NotificationManager.IMPORTANCE_LOW).apply { setShowBadge(false) })
        }
    }

    private lateinit var cm: ConnectivityManager
    private lateinit var pm: PowerManager
    private var multicast: WifiManager.MulticastLock? = null
    private var lastNetKick = 0L
    private var lastCaps = HashMap<Network, String>()
    private var lastBattery = Pair(-2, false)
    private var lastBatterySent = 0L

    private val netCallback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = kick("available")
        override fun onLost(network: Network) { lastCaps.remove(network); kick("lost") }
        override fun onLinkPropertiesChanged(network: Network, lp: LinkProperties) = kick("addresses")
        override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
            // Signal strength changes arrive constantly; only a change of transport or validation matters.
            val sig = "${caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)}${caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)}" +
                "${caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)}${caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)}"
            if (lastCaps.put(network, sig) != sig) kick("capabilities")
        }
    }

    private val stateReceiver = object : BroadcastReceiver() {
        override fun onReceive(c: Context, i: Intent) {
            when (i.action) {
                Intent.ACTION_SCREEN_ON, Intent.ACTION_USER_PRESENT -> setIdle(false)
                Intent.ACTION_SCREEN_OFF -> setIdle(true)
                PowerManager.ACTION_DEVICE_IDLE_MODE_CHANGED -> if (!pm.isDeviceIdleMode) kick("left doze")
                Intent.ACTION_BATTERY_CHANGED -> battery(i)
            }
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        Hub.init(this)
        channels(this)
        cm = getSystemService(ConnectivityManager::class.java)
        pm = getSystemService(PowerManager::class.java)
        startFg()
        if (!Hub.start(this)) { stopSelf(); return }
        instance = this
        try { cm.registerDefaultNetworkCallback(netCallback) } catch (e: Exception) { Log.w(Hub.TAG, "network callback: $e") }
        val f = IntentFilter().apply {
            addAction(Intent.ACTION_SCREEN_ON); addAction(Intent.ACTION_SCREEN_OFF); addAction(Intent.ACTION_USER_PRESENT)
            addAction(PowerManager.ACTION_DEVICE_IDLE_MODE_CHANGED); addAction(Intent.ACTION_BATTERY_CHANGED)
        }
        registerReceiver(stateReceiver, f)
        Sms.watch(this)
        Calls.watch(this)
        setIdle(!pm.isInteractive)
        update()
    }

    private fun startFg() {
        val n = buildNotification()
        if (Build.VERSION.SDK_INT >= 29) startForeground(1, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE) else startForeground(1, n)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_PAUSE -> { pause(); return START_NOT_STICKY }
            ACTION_WAKE -> wake()
        }
        return START_STICKY
    }

    /** The user said stop: nothing runs, nothing reconnects, until they resume in the app. */
    private fun pause() {
        Hub.paused = true
        cancelAlarm()
        Ring.set(false)
        Cast.stopAll()
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
        // The core has no off switch short of the process; this is the honest way to stop it.
        Hub.main.postDelayed({ android.os.Process.killProcess(android.os.Process.myPid()) }, 300)
    }

    override fun onDestroy() {
        instance = null
        try { cm.unregisterNetworkCallback(netCallback) } catch (e: Exception) {}
        try { unregisterReceiver(stateReceiver) } catch (e: Exception) {}
        releaseMulticast()
        super.onDestroy()
    }

    private fun kick(why: String) {
        val now = SystemClock.elapsedRealtime()
        if (now - lastNetKick < 300) return
        lastNetKick = now
        Log.d(Hub.TAG, "network: $why")
        Hub.io.execute { Hub.call("op" to "net"); Hub.main.postDelayed({ Hub.refreshPeers(); update() }, 1500) }
    }

    private fun setIdle(idle: Boolean) {
        Hub.io.execute {
            Hub.call("op" to "mode", "idle" to idle)
            if (!idle) Hub.call("op" to "net")
        }
        if (idle) scheduleAlarm() else cancelAlarm()
        update()
    }

    // While the screen is off the CPU sleeps and so do the core's timers. An alarm that is
    // allowed in doze wakes us now and then to check the link and redial if it died.
    private fun alarmIntent() = PendingIntent.getService(this, 7, Intent(this, ConnectionService::class.java).setAction(ACTION_WAKE),
        PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE)

    private fun scheduleAlarm() {
        try {
            getSystemService(AlarmManager::class.java).setAndAllowWhileIdle(AlarmManager.ELAPSED_REALTIME_WAKEUP, SystemClock.elapsedRealtime() + WAKE_EVERY_MS, alarmIntent())
        } catch (e: Exception) { Log.w(Hub.TAG, "alarm: $e") }
    }

    private fun cancelAlarm() { try { getSystemService(AlarmManager::class.java).cancel(alarmIntent()) } catch (e: Exception) {} }

    private fun wake() {
        val wl = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "dragline:wake")
        wl.acquire(8000)
        Hub.io.execute { Hub.call("op" to "net") }
        if (!pm.isInteractive) scheduleAlarm()
    }

    private fun battery(i: Intent) {
        val b = Battery.parse(i)
        val now = SystemClock.elapsedRealtime()
        if (b == lastBattery) return
        // Charging state goes at once; a level change at most once a minute.
        if (b.second == lastBattery.second && now - lastBatterySent < 60_000) return
        lastBattery = b; lastBatterySent = now
        Hub.io.execute { Hub.sendAll(null, jo("t" to "battery", "level" to b.first, "charging" to b.second), null, 60) }
    }

    private fun releaseMulticast() { try { multicast?.let { if (it.isHeld) it.release() } } catch (e: Exception) {} }

    fun update() {
        val peers = Hub.peers
        // LAN beacons only reach us with the multicast lock; hold it just while searching with the screen on.
        val searching = peers.any { !it.up } && pm.isInteractive
        try {
            if (searching) {
                if (multicast == null) multicast = (applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager).createMulticastLock("dragline").apply { setReferenceCounted(false) }
                multicast?.acquire()
            } else releaseMulticast()
        } catch (e: Exception) {}
        try { getSystemService(NotificationManager::class.java).notify(1, buildNotification()) } catch (e: Exception) {}
    }

    private fun buildNotification(): Notification {
        val peers = Hub.peers
        val up = peers.filter { it.up }
        val title = when {
            peers.isEmpty() -> "No desktop paired"
            up.isEmpty() -> "Looking for ${peers.joinToString { it.name }}"
            else -> "Connected to ${up.joinToString { it.name }}"
        }
        val text = when {
            peers.isEmpty() -> "Open Dragline to pair"
            up.isEmpty() -> "Will reconnect by itself"
            else -> up.joinToString { rungName(it.rung) + (it.rtt?.let { r -> " · $r ms" } ?: "") }
        }
        val open = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        val clip = PendingIntent.getActivity(this, 1, Intent(this, ClipActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK), PendingIntent.FLAG_IMMUTABLE)
        val pause = PendingIntent.getService(this, 2, Intent(this, ConnectionService::class.java).setAction(ACTION_PAUSE), PendingIntent.FLAG_IMMUTABLE)
        return Notification.Builder(this, CH_STATUS)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle(title).setContentText(text)
            .setContentIntent(open).setOngoing(true).setOnlyAlertOnce(true).setShowWhen(false)
            .setCategory(Notification.CATEGORY_SERVICE)
            .addAction(Notification.Action.Builder(null, "Send clipboard", clip).build())
            .addAction(Notification.Action.Builder(null, "Pause", pause).build())
            .build()
    }
}

fun rungName(r: String?): String = when (r) {
    "usb" -> "USB"; "lan" -> "Local network"; "tailscale" -> "Tailscale"; "public" -> "Internet"; "relay" -> "Relay"; else -> "Connected"
}

class BootReceiver : BroadcastReceiver() {
    override fun onReceive(ctx: Context, intent: Intent) {
        when (intent.action) {
            Intent.ACTION_BOOT_COMPLETED, Intent.ACTION_MY_PACKAGE_REPLACED, "android.intent.action.QUICKBOOT_POWERON" -> ConnectionService.ensure(ctx)
        }
    }
}
