package hop.app.ui

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color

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
