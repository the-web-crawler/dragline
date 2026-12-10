package com.twc.dragline.input

import kotlin.math.abs
import kotlin.math.hypot

const val BUTTON_LEFT = 1
const val BUTTON_MIDDLE = 2
const val BUTTON_RIGHT = 4

/**
 * Turns finger touches into mouse actions. Ported from Trapdoor, where it drives a VNC pointer. Pure logic (no Android types) so it can be tested.
 *
 * Trackpad mode (default): one finger moves the pointer; tap = left click; tap then drag, or
 * hold then drag = left drag; two-finger tap = right click; two-finger drag = scroll;
 * three-finger tap = keyboard.
 * Direct mode: the pointer jumps to the finger; tap = left click; hold = right click;
 * drag = left drag; two fingers scroll and right-click the same way.
 */
class Gestures(private val out: Output, private val cfg: Config) {

    interface Output {
        fun moveBy(dx: Float, dy: Float)          // view pixels
        fun moveTo(x: Float, y: Float)            // view pixels
        fun buttons(mask: Int)                     // BUTTON_* bits
        fun scroll(dx: Int, dy: Int)               // wheel notches; dy > 0 scrolls down
        fun toggleKeyboard()
        fun feedback()                              // a hold turned into a press
    }

    class Config(
        var slop: Float = 16f,
        var scrollStep: Float = 40f,
        var speed: Float = 1f,
        var direct: Boolean = false,
        var natural: Boolean = true,
        val tapMs: Long = 300,
        val holdMs: Long = 450,
        val doubleTapMs: Long = 320,
    )

    enum class Action { DOWN, POINTER_DOWN, MOVE, POINTER_UP, UP, CANCEL }

    private val lastX = HashMap<Int, Float>()
    private val lastY = HashMap<Int, Float>()
    private var startX = 0f; private var startY = 0f
    private var downTime = 0L
    private var maxFingers = 0
    private var moved = false
    private var dragging = false
    private var holdArmed = false
    private var holdUsed = false
    private var tapDrag = false
    private var lastTapTime = -10_000L
    private var lastTapX = 0f; private var lastTapY = 0f
    private var scrolling = false
    private var multiTravel = 0f
    private var accX = 0f; private var accY = 0f

    /** When [tick] should be called next for a pending hold, or -1. */
    val holdDeadline: Long get() = if (holdArmed) downTime + cfg.holdMs else -1

    /**
     * @param ids,xs,ys the pointers present in the event (for UP/POINTER_UP, including the one lifting)
     * @param actionId the pointer going down or up, for DOWN/POINTER_DOWN/POINTER_UP/UP
     */
    fun touch(action: Action, count: Int, ids: IntArray, xs: FloatArray, ys: FloatArray, actionId: Int, time: Long) {
        when (action) {
            Action.DOWN -> {
                lastX.clear(); lastY.clear()
                lastX[ids[0]] = xs[0]; lastY[ids[0]] = ys[0]
                startX = xs[0]; startY = ys[0]; downTime = time
                maxFingers = 1; moved = false; scrolling = false; holdUsed = false
                multiTravel = 0f; accX = 0f; accY = 0f
                holdArmed = true
                tapDrag = !cfg.direct && time - lastTapTime < cfg.doubleTapMs &&
                    hypot(xs[0] - lastTapX, ys[0] - lastTapY) < cfg.slop * 4
                if (cfg.direct) out.moveTo(xs[0], ys[0])
            }
            Action.POINTER_DOWN -> {
                for (i in 0 until count) { lastX[ids[i]] = xs[i]; lastY[ids[i]] = ys[i] }
                if (count > maxFingers) maxFingers = count
                if (!dragging) { holdArmed = false; tapDrag = false }
            }
            Action.MOVE -> move(count, ids, xs, ys)
            Action.POINTER_UP -> { lastX.remove(actionId); lastY.remove(actionId) }
            Action.UP -> up(time)
            Action.CANCEL -> { if (dragging) out.buttons(0); dragging = false; holdArmed = false; lastX.clear(); lastY.clear() }
        }
    }

    fun tick(time: Long) {
        if (!holdArmed || moved || maxFingers != 1 || time < downTime + cfg.holdMs) return
        holdArmed = false; holdUsed = true
        out.feedback()
        if (cfg.direct) { out.buttons(BUTTON_RIGHT); out.buttons(0) }
        else { dragging = true; out.buttons(BUTTON_LEFT) }
    }

    private fun move(count: Int, ids: IntArray, xs: FloatArray, ys: FloatArray) {
        var sdx = 0f; var sdy = 0f; var n = 0
        for (i in 0 until count) {
            val px = lastX[ids[i]] ?: continue; val py = lastY[ids[i]] ?: continue
            sdx += xs[i] - px; sdy += ys[i] - py; n++
            lastX[ids[i]] = xs[i]; lastY[ids[i]] = ys[i]
        }
        if (n == 0) return
        if (maxFingers == 1 || dragging) {
            val dx = sdx / n; val dy = sdy / n
            if (!moved && hypot(xs[0] - startX, ys[0] - startY) > cfg.slop) {
                moved = true; holdArmed = false
                if (!dragging && !holdUsed && (tapDrag || cfg.direct)) { dragging = true; out.buttons(BUTTON_LEFT) }
            }
            if (!moved) return
            if (cfg.direct) out.moveTo(xs[0], ys[0])
            else {
                val g = gain(hypot(dx, dy))
                out.moveBy(dx * g, dy * g)
            }
        } else if (maxFingers == 2 && count >= 2) {
            val dx = sdx / n; val dy = sdy / n
            multiTravel += hypot(dx, dy)
            if (!scrolling && multiTravel > cfg.slop) scrolling = true
            if (!scrolling) return
            // Natural scrolling: content follows the fingers.
            if (cfg.natural) { accY -= dy; accX -= dx } else { accY += dy; accX += dx }
            while (accY >= cfg.scrollStep) { out.scroll(0, 1); accY -= cfg.scrollStep }
            while (accY <= -cfg.scrollStep) { out.scroll(0, -1); accY += cfg.scrollStep }
            while (accX >= cfg.scrollStep) { out.scroll(1, 0); accX -= cfg.scrollStep }
            while (accX <= -cfg.scrollStep) { out.scroll(-1, 0); accX += cfg.scrollStep }
        } else {
            multiTravel += hypot(sdx / n, sdy / n)
        }
    }

    private fun up(time: Long) {
        holdArmed = false
        val quick = time - downTime <= cfg.tapMs
        when {
            dragging -> { out.buttons(0); dragging = false; lastTapTime = -10_000L }
            maxFingers == 1 && !moved && !holdUsed && (quick || cfg.direct) -> {
                out.buttons(BUTTON_LEFT); out.buttons(0)
                lastTapTime = time; lastTapX = startX; lastTapY = startY
            }
            maxFingers == 2 && !scrolling && time - downTime <= cfg.tapMs + 150 -> {
                out.buttons(BUTTON_RIGHT); out.buttons(0); lastTapTime = -10_000L
            }
            maxFingers == 3 && multiTravel < cfg.slop * 3 && time - downTime <= cfg.tapMs + 250 -> out.toggleKeyboard()
        }
        lastX.clear(); lastY.clear()
    }

    /** Pointer acceleration: slow moves are precise, fast flicks cross the screen. */
    private fun gain(dist: Float): Float {
        val accel = (0.9f + 0.06f * abs(dist)).coerceAtMost(3f)
        return cfg.speed * accel
    }
}
