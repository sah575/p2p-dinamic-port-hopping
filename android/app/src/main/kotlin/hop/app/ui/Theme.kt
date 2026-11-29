package hop.app.ui

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.scale

// Masaüstüyle aynı vurgu renkleri (desktop/ui-src: --accent, --accent2).
private val Accent = Color(0xFF6366F1)
private val Accent2 = Color(0xFF22D3EE)
val Online = Color(0xFF4ADE80)

private val Dark = darkColorScheme(
    primary = Accent,
    secondary = Accent2,
    background = Color(0xFF0F1115),
    surface = Color(0xFF161922),
    surfaceVariant = Color(0xFF1E2230),
)

private val Light = lightColorScheme(
    primary = Accent,
    secondary = Color(0xFF0891B2),
)

@Composable
fun HopTheme(content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = if (isSystemInDarkTheme()) Dark else Light, content = content)
}

/** Uygulama logosu (ikonun kendisi): mor zemin + ön katman çizimi. */
@Composable
fun AppLogo(size: androidx.compose.ui.unit.Dp) {
    androidx.compose.foundation.layout.Box(
        androidx.compose.ui.Modifier
            .size(size)
            .clip(androidx.compose.foundation.shape.RoundedCornerShape(size * 0.24f))
            .background(Color(0xFF4F46E5)),
    ) {
        androidx.compose.foundation.Image(
            androidx.compose.ui.res.painterResource(hop.app.R.drawable.ic_launcher_foreground),
            contentDescription = "hop4z",
            modifier = androidx.compose.ui.Modifier.fillMaxSize().scale(1.45f),
        )
    }
}
