package com.twc.dragline

import android.Manifest
import android.app.Activity
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.PowerManager
import android.provider.Settings
import org.json.JSONObject

/** One row of the permission checklist: what a feature needs and how to ask for it. */
class Perm(val key: String, val title: String, val why: String, val granted: (Context) -> Boolean, val ask: (Activity) -> Unit)

object Perms {
    fun has(ctx: Context, vararg p: String) = p.all { ctx.checkSelfPermission(it) == PackageManager.PERMISSION_GRANTED }

    val SMS = arrayOf(Manifest.permission.READ_SMS, Manifest.permission.SEND_SMS)
    val CONTACTS = arrayOf(Manifest.permission.READ_CONTACTS)
    val CALLS = arrayOf(Manifest.permission.READ_PHONE_STATE, Manifest.permission.READ_CALL_LOG, Manifest.permission.ANSWER_PHONE_CALLS, Manifest.permission.CALL_PHONE)

    fun sms(ctx: Context) = has(ctx, *SMS)
    fun contacts(ctx: Context) = has(ctx, *CONTACTS)
    fun calls(ctx: Context) = has(ctx, *CALLS)
    fun postNotifications(ctx: Context) = Build.VERSION.SDK_INT < 33 || has(ctx, Manifest.permission.POST_NOTIFICATIONS)

    fun files(ctx: Context) = if (Build.VERSION.SDK_INT >= 30) Environment.isExternalStorageManager()
    else has(ctx, Manifest.permission.WRITE_EXTERNAL_STORAGE)

    fun notificationListener(ctx: Context): Boolean {
        val flat = Settings.Secure.getString(ctx.contentResolver, "enabled_notification_listeners") ?: return false
        return flat.split(':').any { ComponentName.unflattenFromString(it)?.packageName == ctx.packageName }
    }

    fun accessibility(ctx: Context): Boolean {
        val flat = Settings.Secure.getString(ctx.contentResolver, Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES) ?: return false
        return flat.split(':').any { ComponentName.unflattenFromString(it)?.packageName == ctx.packageName }
    }

    fun batteryExempt(ctx: Context) = (ctx.getSystemService(Context.POWER_SERVICE) as PowerManager).isIgnoringBatteryOptimizations(ctx.packageName)

    private fun open(a: Activity, action: String, withPackage: Boolean = false) {
        try {
            a.startActivity(Intent(action).apply { if (withPackage) data = Uri.parse("package:${a.packageName}") })
        } catch (e: Exception) {
            try { a.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:${a.packageName}"))) } catch (e2: Exception) {}
        }
    }

    val all: List<Perm> = listOf(
        Perm("battery", "Run in the background", "So Android does not cut the connection when the screen is off.", ::batteryExempt) {
            open(it, Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, true)
        },
        Perm("post", "Show notifications", "For the connection status, ringing and screen-share prompts.", ::postNotifications) {
            if (Build.VERSION.SDK_INT >= 33) it.requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
        },
        Perm("notifications", "Read notifications", "To show this phone's notifications on the desktop and act on them.", ::notificationListener) {
            open(it, Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS)
        },
        Perm("sms", "Text messages", "To read and send texts from the desktop.", ::sms) { it.requestPermissions(SMS, 2) },
        Perm("contacts", "Contacts", "To show names instead of numbers.", ::contacts) { it.requestPermissions(CONTACTS, 3) },
        Perm("calls", "Phone calls", "To show who is calling and to answer, hang up or dial from the desktop.", ::calls) { it.requestPermissions(CALLS, 4) },
        Perm("files", "All files", "So the desktop can browse this phone's storage, and downloads land in Downloads.", ::files) {
            if (Build.VERSION.SDK_INT >= 30) open(it, Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, true)
            else it.requestPermissions(arrayOf(Manifest.permission.WRITE_EXTERNAL_STORAGE, Manifest.permission.READ_EXTERNAL_STORAGE), 5)
        },
        Perm("control", "Accessibility service", "To let the desktop tap and type on this phone, and to sync the clipboard automatically.", ::accessibility) {
            open(it, Settings.ACTION_ACCESSIBILITY_SETTINGS)
        },
    )

    /** The Android-side state of each protocol feature, for `info.perms`. */
    fun map(ctx: Context): JSONObject {
        fun s(ok: Boolean) = if (ok) "ok" else "needs-permission"
        return jo(
            "clipboard" to "ok", "ring" to "ok", "screen" to "ok",
            "notifications" to s(notificationListener(ctx)), "sms" to s(sms(ctx)), "contacts" to s(contacts(ctx)),
            "calls" to s(calls(ctx)), "files" to s(files(ctx)), "control" to s(accessibility(ctx)),
            "clipboard_auto" to s(accessibility(ctx)), "background" to s(batteryExempt(ctx)),
        )
    }
}
