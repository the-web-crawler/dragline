package com.twc.dragline

import android.app.Activity
import android.content.Context
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.content.res.ColorStateList
import android.os.Build
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView

/** A small palette and a few view builders; the whole UI is built in code. */
class Look(val ctx: Context) {
    val dark = ctx.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
    val bg = if (dark) 0xFF0E1116.toInt() else 0xFFF4F5F7.toInt()
    val card = if (dark) 0xFF181C23.toInt() else Color.WHITE
    val line = if (dark) 0xFF2A303A.toInt() else 0xFFE1E4EA.toInt()
    val ink = if (dark) 0xFFE9ECF1.toInt() else 0xFF14171C.toInt()
    val dim = if (dark) 0xFF98A1AE.toInt() else 0xFF5C6572.toInt()
    val accent = if (dark) 0xFF7CC4A4.toInt() else 0xFF1F7A5A.toInt()
    val onAccent = if (dark) 0xFF0B1A14.toInt() else Color.WHITE
    val warn = if (dark) 0xFFE8B15C.toInt() else 0xFFA4660A.toInt()
    val bad = if (dark) 0xFFEF8377.toInt() else 0xFFB3362A.toInt()

    fun dp(v: Number): Int = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, v.toFloat(), ctx.resources.displayMetrics).toInt()

    fun text(s: CharSequence, size: Float = 15f, color: Int = ink, bold: Boolean = false): TextView = TextView(ctx).apply {
        text = s; textSize = size; setTextColor(color)
        if (bold) typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        setLineSpacing(0f, 1.15f)
    }

    fun round(color: Int, radius: Float, stroke: Int? = null) = GradientDrawable().apply {
        setColor(color); cornerRadius = dp(radius).toFloat()
        if (stroke != null) setStroke(dp(1), stroke)
    }

    fun button(label: String, primary: Boolean = false, onClick: (View) -> Unit): TextView = TextView(ctx).apply {
        text = label; textSize = 14f; gravity = Gravity.CENTER
        typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        setTextColor(if (primary) onAccent else ink)
        val shape = if (primary) round(accent, 10f) else round(card, 10f, line)
        background = RippleDrawable(ColorStateList.valueOf(0x33888888), shape, round(Color.WHITE, 10f))
        setPadding(dp(14), dp(10), dp(14), dp(10)); minHeight = dp(44); minWidth = dp(48)
        isClickable = true; isFocusable = true
        setOnClickListener(onClick)
    }

    fun badge(label: String, color: Int): TextView = text(label, 12f, color, true).apply {
        background = round((color and 0x00FFFFFF) or 0x22000000, 20f)
        setPadding(dp(9), dp(3), dp(9), dp(3))
    }

    fun column(pad: Int = 0): LinearLayout = LinearLayout(ctx).apply { orientation = LinearLayout.VERTICAL; setPadding(dp(pad), dp(pad), dp(pad), dp(pad)) }
    fun row(): LinearLayout = LinearLayout(ctx).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL }

    fun card(): LinearLayout = column(16).apply { background = round(card, 16f, line) }

    fun gap(h: Int) = View(ctx).apply { layoutParams = LinearLayout.LayoutParams(dp(h), dp(h)) }
}

fun LinearLayout.add(v: View, w: Int = ViewGroup.LayoutParams.MATCH_PARENT, h: Int = ViewGroup.LayoutParams.WRAP_CONTENT, weight: Float = 0f, top: Int = 0, left: Int = 0): View {
    val d = resources.displayMetrics.density
    addView(v, LinearLayout.LayoutParams(w, h, weight).apply { topMargin = (top * d).toInt(); leftMargin = (left * d).toInt() })
    return v
}

const val WRAP = ViewGroup.LayoutParams.WRAP_CONTENT
const val FILL = ViewGroup.LayoutParams.MATCH_PARENT

/** A scrolling page with a title, padded clear of the system bars. Returns the content column. */
fun Activity.page(look: Look, title: String, subtitle: String? = null): LinearLayout {
    window.statusBarColor = look.bg
    window.navigationBarColor = look.bg
    if (!look.dark) window.decorView.systemUiVisibility = View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR or (if (Build.VERSION.SDK_INT >= 26) View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR else 0)
    val col = look.column().apply { setPadding(look.dp(18), look.dp(20), look.dp(18), look.dp(28)) }
    col.add(look.text(title, 26f, look.ink, true))
    if (subtitle != null) col.add(look.text(subtitle, 14f, look.dim), top = 4)
    val scroll = ScrollView(this).apply { setBackgroundColor(look.bg); isFillViewport = true; addView(col) }
    scroll.setOnApplyWindowInsetsListener { v, insets ->
        @Suppress("DEPRECATION")
        v.setPadding(insets.systemWindowInsetLeft, insets.systemWindowInsetTop, insets.systemWindowInsetRight, insets.systemWindowInsetBottom)
        insets
    }
    setContentView(scroll)
    return col
}
