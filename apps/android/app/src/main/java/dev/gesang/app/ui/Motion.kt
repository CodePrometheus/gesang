package dev.gesang.app.ui

import android.provider.Settings
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.foundation.interaction.InteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.IntSize

/** Shared critically-damped physical spring constants for fluid Compose motion. */
object GesangMotion {
    val settleSpring =
        spring<Float>(
            dampingRatio = Spring.DampingRatioNoBouncy,
            stiffness = Spring.StiffnessMediumLow,
        )

    val settleSizeSpring =
        spring<IntSize>(
            dampingRatio = Spring.DampingRatioNoBouncy,
            stiffness = Spring.StiffnessMediumLow,
        )

    val pressSpring =
        spring<Float>(
            dampingRatio = Spring.DampingRatioNoBouncy,
            stiffness = Spring.StiffnessMedium,
        )
}

/** Returns `true` when the user disabled system animations (animator duration scale == 0). */
@Composable
fun rememberReducedMotion(): Boolean {
    val context = LocalContext.current
    return Settings.Global.getFloat(
        context.contentResolver,
        Settings.Global.ANIMATOR_DURATION_SCALE,
        1f,
    ) == 0f
}

/** Instantaneous tactile scale feedback on pointer-down, respecting reduced-motion settings. */
@Composable
fun Modifier.tactilePress(
    interactionSource: InteractionSource,
    enabled: Boolean = true,
    reducedMotion: Boolean = rememberReducedMotion(),
): Modifier {
    val pressed by interactionSource.collectIsPressedAsState()
    val scale by
        animateFloatAsState(
            targetValue = if (pressed && enabled && !reducedMotion) 0.97f else 1f,
            animationSpec = GesangMotion.pressSpring,
            label = "tactilePressScale",
        )
    return if (reducedMotion) {
        this
    } else {
        this.graphicsLayer {
            scaleX = scale
            scaleY = scale
        }
    }
}
