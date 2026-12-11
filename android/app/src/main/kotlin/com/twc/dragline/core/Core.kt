package com.twc.dragline.core

import org.json.JSONObject
import java.nio.ByteBuffer

/** The Rust core (crates/android). Every call is cheap except [request] and `call("pair")`, which block. */
object Core {
    interface Callback {
        /** An application message from a paired device. Called on one native thread; do not block it. */
        fun onMessage(peer: String, head: String, blob: ByteArray?)
        fun onEvent(json: String)
    }

    const val RELIABLE = 0
    const val FAST = 1
    const val MEDIA = 2
    const val BULK = 3

    init { System.loadLibrary("dragline") }

    external fun start(dir: String, name: String, callback: Callback): Boolean
    external fun call(json: String): String
    /** 0 sent or queued, 1 not connected, 2 link busy (dropped), 3 other failure, negative = bad arguments. [BULK] blocks until everything is on its way. */
    external fun send(peer: String, cls: Int, ttl: Int, head: String, blob: ByteArray?): Int
    /** The reply encoded as `[u32 head_len][head][blob]`, or null on timeout/disconnect. */
    external fun request(peer: String, head: String, blob: ByteArray?, timeoutMs: Int, bulk: Boolean): ByteArray?
}

class Reply(val head: JSONObject, val blob: ByteArray) {
    val err: String? get() = if (head.has("err")) head.optString("err") else null
    val detail: String get() = head.optString("detail", err ?: "")

    companion object {
        fun decode(raw: ByteArray?): Reply? {
            if (raw == null || raw.size < 4) return null
            val n = ByteBuffer.wrap(raw, 0, 4).int
            if (n < 0 || raw.size < 4 + n) return null
            return try {
                Reply(JSONObject(String(raw, 4, n, Charsets.UTF_8)), raw.copyOfRange(4 + n, raw.size))
            } catch (e: Exception) { null }
        }
    }
}
