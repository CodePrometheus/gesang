package dev.gesang.app.ui.theme

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp

/** User-selectable theme mode persisted in non-secret UI preferences. */
enum class ThemeMode {
    SYSTEM,
    LIGHT,
    DARK,
}

@Immutable
data class SurfaceColors(
    val soft: Color,
    val bubble: Color,
    val card: Color,
    val success: Color,
    val warning: Color,
)

/** Calibrated design tokens for Warm Paper & Ink (light) and Graphite & Warm Chalk (dark). */
@Immutable
data class GesangColors(
    val canvas: Color,
    val surface: Color,
    val surfaceSubtle: Color,
    val hairline: Color,
    val inkPrimary: Color,
    val inkSecondary: Color,
    val inkTertiary: Color,
    val accent: Color,
    val accentSoft: Color,
    val semanticWorking: Color,
    val semanticNeedsDecision: Color,
    val semanticNeedsDecisionBg: Color,
    val semanticNeedsDecisionInk: Color,
    val semanticDone: Color,
    val semanticDanger: Color,
    val semanticDangerBg: Color,
)

val LightGesangColors =
    GesangColors(
        canvas = Color(0xFFF7F6F3),
        surface = Color(0xFFFFFFFF),
        surfaceSubtle = Color(0xFFEFEDE8),
        hairline = Color(0xFFE6E4DE),
        inkPrimary = Color(0xFF171715),
        inkSecondary = Color(0xFF5D5C57),
        inkTertiary = Color(0xFF64625D),
        accent = Color(0xFF1F5E4B),
        accentSoft = Color(0xFFE6F0EC),
        semanticWorking = Color(0xFF2B6CB0),
        semanticNeedsDecision = Color(0xFFB45309),
        semanticNeedsDecisionBg = Color(0xFFFEF3C7),
        semanticNeedsDecisionInk = Color(0xFF92400E),
        semanticDone = Color(0xFF1E6F50),
        semanticDanger = Color(0xFFB91C1C),
        semanticDangerBg = Color(0xFFFEE2E2),
    )

val DarkGesangColors =
    GesangColors(
        canvas = Color(0xFF111211),
        surface = Color(0xFF191B19),
        surfaceSubtle = Color(0xFF212421),
        hairline = Color(0xFF282B28),
        inkPrimary = Color(0xFFECEBE6),
        inkSecondary = Color(0xFF9D9C95),
        inkTertiary = Color(0xFF91908A),
        accent = Color(0xFF4FA88B),
        accentSoft = Color(0xFF182C25),
        semanticWorking = Color(0xFF60A5FA),
        semanticNeedsDecision = Color(0xFFF59E0B),
        semanticNeedsDecisionBg = Color(0xFF2D2312),
        semanticNeedsDecisionInk = Color(0xFFFCD34D),
        semanticDone = Color(0xFF34D399),
        semanticDanger = Color(0xFFF87171),
        semanticDangerBg = Color(0xFF2D1818),
    )

private val LightScheme =
    lightColorScheme(
        primary = LightGesangColors.accent,
        onPrimary = Color.White,
        primaryContainer = LightGesangColors.accentSoft,
        onPrimaryContainer = LightGesangColors.accent,
        secondary = LightGesangColors.accent,
        onSecondary = Color.White,
        secondaryContainer = LightGesangColors.accentSoft,
        onSecondaryContainer = LightGesangColors.accent,
        tertiary = LightGesangColors.inkSecondary,
        onTertiary = Color.White,
        tertiaryContainer = LightGesangColors.surfaceSubtle,
        onTertiaryContainer = LightGesangColors.inkPrimary,
        background = LightGesangColors.canvas,
        onBackground = LightGesangColors.inkPrimary,
        surface = LightGesangColors.surface,
        onSurface = LightGesangColors.inkPrimary,
        surfaceVariant = LightGesangColors.surfaceSubtle,
        onSurfaceVariant = LightGesangColors.inkSecondary,
        surfaceTint = LightGesangColors.accent,
        surfaceBright = LightGesangColors.surface,
        surfaceDim = LightGesangColors.canvas,
        surfaceContainerLowest = LightGesangColors.surface,
        surfaceContainerLow = LightGesangColors.canvas,
        surfaceContainer = LightGesangColors.surfaceSubtle,
        surfaceContainerHigh = LightGesangColors.surfaceSubtle,
        surfaceContainerHighest = LightGesangColors.hairline,
        outline = LightGesangColors.inkTertiary,
        outlineVariant = LightGesangColors.hairline,
        error = LightGesangColors.semanticDanger,
        onError = Color.White,
        errorContainer = LightGesangColors.semanticDangerBg,
        onErrorContainer = LightGesangColors.semanticDanger,
    )

private val DarkScheme =
    darkColorScheme(
        primary = DarkGesangColors.accent,
        onPrimary = Color(0xFF0E1D18),
        primaryContainer = DarkGesangColors.accentSoft,
        onPrimaryContainer = DarkGesangColors.accent,
        secondary = DarkGesangColors.accent,
        onSecondary = Color(0xFF0E1D18),
        secondaryContainer = DarkGesangColors.accentSoft,
        onSecondaryContainer = DarkGesangColors.accent,
        tertiary = DarkGesangColors.inkSecondary,
        onTertiary = DarkGesangColors.canvas,
        tertiaryContainer = DarkGesangColors.surfaceSubtle,
        onTertiaryContainer = DarkGesangColors.inkPrimary,
        background = DarkGesangColors.canvas,
        onBackground = DarkGesangColors.inkPrimary,
        surface = DarkGesangColors.surface,
        onSurface = DarkGesangColors.inkPrimary,
        surfaceVariant = DarkGesangColors.surfaceSubtle,
        onSurfaceVariant = DarkGesangColors.inkSecondary,
        surfaceTint = DarkGesangColors.accent,
        surfaceBright = DarkGesangColors.surfaceSubtle,
        surfaceDim = DarkGesangColors.canvas,
        surfaceContainerLowest = DarkGesangColors.canvas,
        surfaceContainerLow = DarkGesangColors.surface,
        surfaceContainer = DarkGesangColors.surface,
        surfaceContainerHigh = DarkGesangColors.surfaceSubtle,
        surfaceContainerHighest = DarkGesangColors.hairline,
        outline = DarkGesangColors.inkTertiary,
        outlineVariant = DarkGesangColors.hairline,
        error = DarkGesangColors.semanticDanger,
        onError = Color(0xFF2B0E0E),
        errorContainer = DarkGesangColors.semanticDangerBg,
        onErrorContainer = DarkGesangColors.semanticDanger,
    )

val LocalGesangColors = staticCompositionLocalOf { LightGesangColors }

val LocalSurfaceColors = staticCompositionLocalOf {
    SurfaceColors(
        soft = LightGesangColors.surfaceSubtle,
        bubble = LightGesangColors.surfaceSubtle,
        card = LightGesangColors.surface,
        success = LightGesangColors.semanticDone,
        warning = LightGesangColors.semanticNeedsDecision,
    )
}

/** Dedicated monospace text style for shell commands, branches, paths, and tabular counters. */
val GesangMonoStyle =
    TextStyle(
        fontFamily = FontFamily.Monospace,
        fontSize = 12.sp,
        lineHeight = 17.sp,
        fontWeight = FontWeight.Normal,
        fontFeatureSettings = "tnum",
    )

/** Strict 5-step typography scale matching the Quiet Precision Instrument specification. */
private val AppTypography =
    Typography(
        headlineMedium =
            TextStyle(
                fontSize = 22.sp,
                lineHeight = 28.sp,
                fontWeight = FontWeight.SemiBold,
                letterSpacing = (-0.3).sp,
                fontFamily = FontFamily.SansSerif,
            ),
        headlineSmall =
            TextStyle(
                fontSize = 22.sp,
                lineHeight = 28.sp,
                fontWeight = FontWeight.SemiBold,
                letterSpacing = (-0.3).sp,
                fontFamily = FontFamily.SansSerif,
            ),
        titleLarge =
            TextStyle(
                fontSize = 22.sp,
                lineHeight = 28.sp,
                fontWeight = FontWeight.SemiBold,
                letterSpacing = (-0.3).sp,
                fontFamily = FontFamily.SansSerif,
            ),
        titleMedium =
            TextStyle(
                fontSize = 16.sp,
                lineHeight = 22.sp,
                fontWeight = FontWeight.Medium,
                fontFamily = FontFamily.SansSerif,
            ),
        titleSmall =
            TextStyle(
                fontSize = 16.sp,
                lineHeight = 22.sp,
                fontWeight = FontWeight.Medium,
                fontFamily = FontFamily.SansSerif,
            ),
        bodyLarge =
            TextStyle(
                fontSize = 15.sp,
                lineHeight = 22.sp,
                fontWeight = FontWeight.Normal,
                fontFamily = FontFamily.SansSerif,
            ),
        bodyMedium =
            TextStyle(
                fontSize = 15.sp,
                lineHeight = 22.sp,
                fontWeight = FontWeight.Normal,
                fontFamily = FontFamily.SansSerif,
            ),
        bodySmall =
            TextStyle(
                fontSize = 13.sp,
                lineHeight = 18.sp,
                fontWeight = FontWeight.Normal,
                fontFamily = FontFamily.SansSerif,
                fontFeatureSettings = "tnum",
            ),
        labelLarge =
            TextStyle(
                fontSize = 13.sp,
                lineHeight = 18.sp,
                fontWeight = FontWeight.Medium,
                fontFamily = FontFamily.SansSerif,
            ),
        labelMedium =
            TextStyle(
                fontSize = 13.sp,
                lineHeight = 18.sp,
                fontWeight = FontWeight.Medium,
                fontFamily = FontFamily.SansSerif,
                fontFeatureSettings = "tnum",
            ),
        labelSmall =
            TextStyle(
                fontSize = 12.sp,
                lineHeight = 17.sp,
                fontWeight = FontWeight.Normal,
                fontFamily = FontFamily.Monospace,
                fontFeatureSettings = "tnum",
            ),
    )

@Composable
fun GesangTheme(darkTheme: Boolean = isSystemInDarkTheme(), content: @Composable () -> Unit) {
    val tokens = if (darkTheme) DarkGesangColors else LightGesangColors
    val surfaceColors =
        SurfaceColors(
            soft = tokens.surfaceSubtle,
            bubble = tokens.surfaceSubtle,
            card = tokens.surface,
            success = tokens.semanticDone,
            warning = tokens.semanticNeedsDecision,
        )
    CompositionLocalProvider(
        LocalGesangColors provides tokens,
        LocalSurfaceColors provides surfaceColors,
    ) {
        MaterialTheme(
            colorScheme = if (darkTheme) DarkScheme else LightScheme,
            typography = AppTypography,
            content = content,
        )
    }
}
