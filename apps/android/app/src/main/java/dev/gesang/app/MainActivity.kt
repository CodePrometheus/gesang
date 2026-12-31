package dev.gesang.app

import android.content.ActivityNotFoundException
import android.content.Intent
import android.graphics.Color
import android.os.Bundle
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.fragment.app.FragmentActivity
import androidx.browser.customtabs.CustomTabsIntent
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.runtime.LaunchedEffect
import androidx.core.net.toUri
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.gesang.app.ui.GesangApp
import dev.gesang.app.ui.theme.GesangTheme
import dev.gesang.app.ui.theme.ThemeMode

class MainActivity : FragmentActivity() {
    private val model by viewModels<AppViewModel>()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        handleIntent(intent)
        setContent {
            val state = model.state.collectAsStateWithLifecycle().value
            val systemDark = isSystemInDarkTheme()
            val darkTheme =
                when (state.themeMode) {
                    ThemeMode.SYSTEM -> systemDark
                    ThemeMode.LIGHT -> false
                    ThemeMode.DARK -> true
                }
            LaunchedEffect(darkTheme) {
                val bar =
                    if (darkTheme) SystemBarStyle.dark(Color.TRANSPARENT)
                    else SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT)
                enableEdgeToEdge(statusBarStyle = bar, navigationBarStyle = bar)
            }
            LaunchedEffect(state.browserDestination) {
                state.browserDestination?.let { destination ->
                    try {
                        CustomTabsIntent.Builder()
                            .build()
                            .launchUrl(this@MainActivity, destination.toUri())
                    } catch (_: ActivityNotFoundException) {
                        model.browserUnavailable()
                    }
                    model.browserOpened()
                }
            }
            GesangTheme(darkTheme = darkTheme) { GesangApp(state, model) }
        }
    }

    override fun onStart() {
        super.onStart()
        model.foreground()
    }

    override fun onStop() {
        model.background()
        super.onStop()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleIntent(intent)
    }

    private fun handleIntent(intent: Intent) {
        val callback = intent.data
        if (callback?.scheme == "dev.gesang.app" &&
            callback.host.isNullOrEmpty() &&
            callback.path == "/oauth/callback"
        ) {
            model.completeSignIn(callback.toString())
        } else if (intent.hasExtra("eventId")) {
            val hubKind = intent.getStringExtra("hubKind")
            val nodeId = intent.getStringExtra("nodeId")
            if (hubKind != null && nodeId != null && isValidUuid(nodeId)) {
                val rawDecisionId = intent.getStringExtra("decisionId")
                val safeDecisionId = rawDecisionId?.takeIf(::isValidUuid)
                model.openHubNotification(
                    kind = hubKind,
                    nodeId = nodeId,
                    decisionId = safeDecisionId,
                    sessionId = intent.getStringExtra("sessionId"),
                )
            } else {
                val agentId = intent.getStringExtra("agentId")
                val goalId = intent.getStringExtra("goalId")
                if (agentId != null && isValidUuid(agentId) && goalId != null) {
                    model.openNotification(agentId, goalId)
                }
            }
        }
    }

    private fun isValidUuid(raw: String): Boolean =
        runCatching { java.util.UUID.fromString(raw) }.isSuccess
}
