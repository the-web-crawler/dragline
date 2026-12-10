package com.twc.dragline.input

import android.view.KeyEvent

/** Linux evdev key codes: what the desktop injects. Positional, so the desktop's layout decides the character. */
object Keys {
    const val ESC = 1; const val BACKSPACE = 14; const val TAB = 15; const val ENTER = 28
    const val LEFTCTRL = 29; const val LEFTSHIFT = 42; const val RIGHTSHIFT = 54; const val LEFTALT = 56
    const val RIGHTALT = 100; const val LEFTMETA = 125
    const val HOME = 102; const val UP = 103; const val PAGEUP = 104; const val LEFT = 105; const val RIGHT = 106
    const val END = 107; const val DOWN = 108; const val PAGEDOWN = 109; const val INSERT = 110; const val DELETE = 111
    val F = intArrayOf(59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 87, 88)

    private val table: Map<Int, Int> = HashMap<Int, Int>().apply {
        val rows = listOf("qwertyuiop" to 16, "asdfghjkl" to 30, "zxcvbnm" to 44)
        for ((row, base) in rows) for ((i, ch) in row.withIndex()) put(KeyEvent.KEYCODE_A + (ch - 'a'), base + i)
        for (d in 1..9) put(KeyEvent.KEYCODE_0 + d, 1 + d)
        put(KeyEvent.KEYCODE_0, 11)
        put(KeyEvent.KEYCODE_ESCAPE, ESC); put(KeyEvent.KEYCODE_MINUS, 12); put(KeyEvent.KEYCODE_EQUALS, 13)
        put(KeyEvent.KEYCODE_DEL, BACKSPACE); put(KeyEvent.KEYCODE_TAB, TAB)
        put(KeyEvent.KEYCODE_LEFT_BRACKET, 26); put(KeyEvent.KEYCODE_RIGHT_BRACKET, 27); put(KeyEvent.KEYCODE_ENTER, ENTER)
        put(KeyEvent.KEYCODE_CTRL_LEFT, LEFTCTRL); put(KeyEvent.KEYCODE_SEMICOLON, 39); put(KeyEvent.KEYCODE_APOSTROPHE, 40)
        put(KeyEvent.KEYCODE_GRAVE, 41); put(KeyEvent.KEYCODE_SHIFT_LEFT, LEFTSHIFT); put(KeyEvent.KEYCODE_BACKSLASH, 43)
        put(KeyEvent.KEYCODE_COMMA, 51); put(KeyEvent.KEYCODE_PERIOD, 52); put(KeyEvent.KEYCODE_SLASH, 53)
        put(KeyEvent.KEYCODE_SHIFT_RIGHT, RIGHTSHIFT); put(KeyEvent.KEYCODE_NUMPAD_MULTIPLY, 55); put(KeyEvent.KEYCODE_ALT_LEFT, LEFTALT)
        put(KeyEvent.KEYCODE_SPACE, 57); put(KeyEvent.KEYCODE_CAPS_LOCK, 58)
        for (i in 0 until 12) put(KeyEvent.KEYCODE_F1 + i, F[i])
        put(KeyEvent.KEYCODE_NUM_LOCK, 69); put(KeyEvent.KEYCODE_SCROLL_LOCK, 70)
        put(KeyEvent.KEYCODE_NUMPAD_7, 71); put(KeyEvent.KEYCODE_NUMPAD_8, 72); put(KeyEvent.KEYCODE_NUMPAD_9, 73); put(KeyEvent.KEYCODE_NUMPAD_SUBTRACT, 74)
        put(KeyEvent.KEYCODE_NUMPAD_4, 75); put(KeyEvent.KEYCODE_NUMPAD_5, 76); put(KeyEvent.KEYCODE_NUMPAD_6, 77); put(KeyEvent.KEYCODE_NUMPAD_ADD, 78)
        put(KeyEvent.KEYCODE_NUMPAD_1, 79); put(KeyEvent.KEYCODE_NUMPAD_2, 80); put(KeyEvent.KEYCODE_NUMPAD_3, 81); put(KeyEvent.KEYCODE_NUMPAD_0, 82)
        put(KeyEvent.KEYCODE_NUMPAD_DOT, 83); put(KeyEvent.KEYCODE_NUMPAD_ENTER, 96); put(KeyEvent.KEYCODE_CTRL_RIGHT, 97)
        put(KeyEvent.KEYCODE_NUMPAD_DIVIDE, 98); put(KeyEvent.KEYCODE_SYSRQ, 99); put(KeyEvent.KEYCODE_ALT_RIGHT, RIGHTALT)
        put(KeyEvent.KEYCODE_MOVE_HOME, HOME); put(KeyEvent.KEYCODE_DPAD_UP, UP); put(KeyEvent.KEYCODE_PAGE_UP, PAGEUP)
        put(KeyEvent.KEYCODE_DPAD_LEFT, LEFT); put(KeyEvent.KEYCODE_DPAD_RIGHT, RIGHT); put(KeyEvent.KEYCODE_MOVE_END, END)
        put(KeyEvent.KEYCODE_DPAD_DOWN, DOWN); put(KeyEvent.KEYCODE_PAGE_DOWN, PAGEDOWN); put(KeyEvent.KEYCODE_INSERT, INSERT)
        put(KeyEvent.KEYCODE_FORWARD_DEL, DELETE); put(KeyEvent.KEYCODE_BREAK, 119)
        put(KeyEvent.KEYCODE_META_LEFT, LEFTMETA); put(KeyEvent.KEYCODE_META_RIGHT, 126); put(KeyEvent.KEYCODE_MENU, 127)
    }

    /** The evdev code for a key event. A real keyboard's scan code already is one. */
    fun evdev(e: KeyEvent): Int {
        val virtual = e.deviceId == android.view.KeyCharacterMap.VIRTUAL_KEYBOARD || e.device?.isVirtual != false
        if (!virtual && e.scanCode in 1..255) return e.scanCode
        return table[e.keyCode] ?: 0
    }

    fun ofKeyCode(keyCode: Int): Int = table[keyCode] ?: 0

    private const val PLAIN = "`1234567890-=qwertyuiop[]\\asdfghjkl;'zxcvbnm,./ "
    private const val SHIFTED = "~!@#$%^&*()_+QWERTYUIOP{}|ASDFGHJKL:\"ZXCVBNM<>? "
    private val plainCodes = intArrayOf(41, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 43,
        30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 57)

    /** For Ctrl+C and friends typed on the soft keyboard: the key (on a US layout) and whether it needs Shift. */
    fun ofChar(c: Char): Pair<Int, Boolean>? {
        var i = PLAIN.indexOf(c)
        if (i >= 0) return Pair(plainCodes[i], false)
        i = SHIFTED.indexOf(c)
        if (i >= 0) return Pair(plainCodes[i], true)
        return when (c) { '\n' -> Pair(ENTER, false); '\t' -> Pair(TAB, false); else -> null }
    }
}
