package com.voipc.app

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTrack
import android.os.Handler
import android.os.Looper
import android.util.Log
import org.json.JSONArray
import kotlin.math.PI
import kotlin.math.pow
import kotlin.math.sin

/**
 * The built-in notification tones: a cue's notes, which the page sends (its table is
 * client/src/lib/cues.ts), made the way the desktop makes them (src-tauri/src/tones.rs).
 */
object Tones {
    private const val RATE = 48_000
    private const val PEAK = 0.18
    private const val FLOOR = 0.0001
    private const val ATTACK_S = 0.01
    private const val LENGTH_S = 0.12
    private const val MAX_NOTES = 8
    private const val MAX_START_MS = 2_000

    /** Plays `notes`, `[[hz, startMs], …]`: with the call's sound while one is on (the headset, not
     *  the ringer), else as a notification, which a silenced phone keeps quiet. */
    fun play(notes: String, inCall: Boolean) {
        try {
            val samples = render(notes) ?: return
            val track = AudioTrack.Builder()
                .setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(
                            if (inCall) AudioAttributes.USAGE_VOICE_COMMUNICATION_SIGNALLING
                            else AudioAttributes.USAGE_NOTIFICATION
                        )
                        .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                        .build()
                )
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(RATE)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                        .build()
                )
                .setTransferMode(AudioTrack.MODE_STATIC)
                .setSessionId(AudioManager.AUDIO_SESSION_ID_GENERATE)
                .setBufferSizeInBytes(samples.size * 2)
                .build()
            track.write(samples, 0, samples.size)
            track.play()
            Handler(Looper.getMainLooper()).postDelayed(track::release, samples.size * 1000L / RATE + 500)
        } catch (e: Exception) {
            Log.w("VoIPC", "a tone could not be played", e)
        }
    }

    private fun render(notes: String): ShortArray? {
        val list = JSONArray(notes)
        if (list.length() !in 1..MAX_NOTES) return null
        val cue = (0 until list.length()).map { list.getJSONArray(it) }.map { it.getDouble(0) to it.getInt(1) }
        if (cue.any { (hz, at) -> hz !in 20.0..20_000.0 || at !in 0..MAX_START_MS }) return null
        val length = (LENGTH_S * RATE).toInt()
        val sum = DoubleArray(cue.maxOf { it.second } * RATE / 1000 + length)
        for ((hz, at) in cue) {
            val start = at * RATE / 1000
            for (i in 0 until length) {
                val t = i.toDouble() / RATE
                sum[start + i] += gain(t) * sin(2 * PI * hz * t)
            }
        }
        return ShortArray(sum.size) { (sum[it] * Short.MAX_VALUE).toInt().toShort() }
    }

    /** Up to the peak and down again, both exponentially: no click at either end. */
    private fun gain(t: Double): Double =
        if (t < ATTACK_S) FLOOR * (PEAK / FLOOR).pow(t / ATTACK_S)
        else PEAK * (FLOOR / PEAK).pow((t - ATTACK_S) / (LENGTH_S - ATTACK_S))
}
