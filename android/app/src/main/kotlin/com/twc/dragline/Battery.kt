package com.twc.dragline

import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.BatteryManager

object Battery {
    /** (percent, charging) */
    fun read(ctx: Context): Pair<Int, Boolean> = parse(ctx.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED)))

    fun parse(i: Intent?): Pair<Int, Boolean> {
        if (i == null) return Pair(-1, false)
        val level = i.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)
        val scale = i.getIntExtra(BatteryManager.EXTRA_SCALE, 100).coerceAtLeast(1)
        val st = i.getIntExtra(BatteryManager.EXTRA_STATUS, -1)
        return Pair(if (level < 0) -1 else level * 100 / scale, st == BatteryManager.BATTERY_STATUS_CHARGING || st == BatteryManager.BATTERY_STATUS_FULL)
    }
}
