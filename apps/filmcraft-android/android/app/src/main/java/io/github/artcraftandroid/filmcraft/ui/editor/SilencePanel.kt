package io.github.artcraftandroid.filmcraft.ui.editor

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableDoubleStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import io.github.artcraftandroid.filmcraft.core.SilenceSettings
import io.github.artcraftandroid.filmcraft.ui.DialogButton
import io.github.artcraftandroid.filmcraft.ui.Fc
import io.github.artcraftandroid.filmcraft.ui.FcSize
import io.github.artcraftandroid.filmcraft.ui.FcSlider
import io.github.artcraftandroid.filmcraft.ui.FcType
import io.github.artcraftandroid.filmcraft.ui.PrimaryButton
import io.github.artcraftandroid.filmcraft.ui.SliderRow
import io.github.artcraftandroid.filmcraft.ui.ToolPanel
import kotlin.math.roundToInt

/** Seconds in one tick, for showing a preview's length. */
private const val TICKS_PER_SECOND = 254_016_000_000.0

/** Silence Cut: find quiet stretches, review them, then remove them in one undo step. */
@Composable
fun SilencePanel(ed: EditorController, close: () -> Unit, modifier: Modifier = Modifier) {
    var threshold by remember { mutableDoubleStateOf(-35.0) }
    var minSilence by remember { mutableStateOf(350u) }
    var padding by remember { mutableStateOf(150u) }
    val running = ed.silenceProgress
    val regions = ed.silenceRegions
    val totalTicks = regions?.sumOf { it.duration.toLong() } ?: 0L
    val seconds = totalTicks / TICKS_PER_SECOND
    ToolPanel("Silence Cut", close, modifier, tag = "silence_panel") {
        val pad = Modifier.padding(horizontal = FcSize.PanelPadding)
        Column(Modifier.fillMaxWidth()) {
            when {
                running != null -> {
                    Text(running.stage, style = FcType.Label, color = Fc.Body, modifier = pad)
                    Spacer(Modifier.height(10.dp))
                    Row(Modifier.fillMaxWidth().padding(horizontal = FcSize.PanelPadding), verticalAlignment = Alignment.CenterVertically) {
                        Box(Modifier.weight(1f).height(6.dp).clip(CircleShape).background(Fc.SliderOff)) {
                            Box(Modifier.fillMaxWidth(running.progress.toFloat().coerceIn(0f, 1f)).height(6.dp).clip(CircleShape).background(Fc.Accent))
                        }
                        Spacer(Modifier.height(0.dp))
                        Text("${(running.progress * 100).roundToInt()}%", style = FcType.Value, color = Fc.Secondary, modifier = Modifier.padding(start = 12.dp))
                    }
                    Spacer(Modifier.height(12.dp))
                    Row(Modifier.fillMaxWidth().padding(horizontal = FcSize.PanelPadding), horizontalArrangement = androidx.compose.foundation.layout.Arrangement.End) {
                        Box(Modifier.testTag("silence_stop_button")) { DialogButton("Stop", { ed.cancelSilence() }, filled = false) }
                    }
                }
                regions != null -> {
                    if (regions.isEmpty()) {
                        Text("No silent stretches were long enough to cut.", style = FcType.Body, color = Fc.Body, modifier = pad)
                    } else {
                        Text(
                            "${regions.size} silent stretch${if (regions.size == 1) "" else "es"} · ${String.format("%.1f", seconds)} s would be removed.",
                            style = FcType.Body, color = Fc.Body, modifier = pad,
                        )
                        Spacer(Modifier.height(8.dp))
                        Text("Review the ranges before removing. This is one undoable edit.", style = FcType.BodySmall, color = Fc.Detail, modifier = pad)
                        Spacer(Modifier.height(8.dp))
                        for (r in regions.take(5)) {
                            val at = r.start.toLong() / TICKS_PER_SECOND
                            val len = r.duration.toLong() / TICKS_PER_SECOND
                            Text("at ${String.format("%.1f", at)} s · ${String.format("%.1f", len)} s", style = FcType.Caption, color = Fc.Detail, modifier = pad)
                        }
                        if (regions.size > 5) {
                            Text("and ${regions.size - 5} more", style = FcType.Caption, color = Fc.Detail, modifier = pad)
                        }
                    }
                    val backend = ed.silenceBackend
                    if (backend != null) {
                        Spacer(Modifier.height(8.dp))
                        Text("Backend: $backend", style = FcType.Caption, color = Fc.Detail, modifier = pad)
                    }
                    Spacer(Modifier.height(16.dp))
                    Row(Modifier.fillMaxWidth().padding(horizontal = FcSize.PanelPadding), horizontalArrangement = androidx.compose.foundation.layout.Arrangement.spacedBy(12.dp, Alignment.End)) {
                        DialogButton("Analyze again", { ed.analyseSilence(settings(threshold, minSilence, padding)) }, filled = false)
                        Box(Modifier.testTag("silence_apply_button")) {
                            PrimaryButton("Remove silence", { ed.applySilence(regions) }, enabled = regions.isNotEmpty(), tag = null)
                        }
                    }
                }
                else -> {
                    SliderRow("Silence level", "${threshold.roundToInt()} dB") {
                        FcSlider(
                            fraction = ((threshold + 60.0) / 50.0).toFloat(),
                            onChange = { f -> threshold = (-60.0 + f * 50.0).roundToInt().toDouble() },
                            snapTo = 0.02f,
                            description = "Silence level",
                            tag = "silence_threshold_slider",
                        )
                    }
                    Spacer(Modifier.height(8.dp))
                    SliderRow("Shortest silence", "${minSilence} ms") {
                        FcSlider(
                            fraction = ((minSilence.toInt() - 100) / 1900f),
                            onChange = { f -> minSilence = (100 + f * 1900).roundToInt().coerceIn(100, 2000).toUInt() },
                            snapTo = 50f / 1900f,
                            description = "Shortest silence",
                            tag = "silence_min_slider",
                        )
                    }
                    Spacer(Modifier.height(8.dp))
                    SliderRow("Keep around speech", "$padding ms") {
                        FcSlider(
                            fraction = (padding.toInt() / 500f),
                            onChange = { f -> padding = (f * 500).roundToInt().coerceIn(0, 500).toUInt() },
                            snapTo = 10f / 500f,
                            description = "Audio kept around speech",
                            tag = "silence_padding_slider",
                        )
                    }
                    Spacer(Modifier.height(16.dp))
                    PrimaryButton(
                        "Find silence",
                        { ed.analyseSilence(settings(threshold, minSilence, padding)) },
                        modifier = pad,
                        tag = "silence_analyze_button",
                    )
                    Spacer(Modifier.height(8.dp))
                    Text(
                        "Quiet parts of the mixed timeline are found with the pcm-rms backend. Nothing is removed until you review and confirm.",
                        style = FcType.BodySmall, color = Fc.Detail, modifier = pad,
                    )
                }
            }
            Spacer(Modifier.height(12.dp))
        }
    }
}

private fun settings(threshold: Double, minSilence: UInt, padding: UInt) = SilenceSettings(
    thresholdDb = threshold,
    minSilenceMs = minSilence,
    paddingMs = padding,
    minKeptMs = 1_000u,
    minAudibleMs = 400u,
)
