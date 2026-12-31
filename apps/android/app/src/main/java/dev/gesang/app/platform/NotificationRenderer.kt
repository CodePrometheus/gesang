package dev.gesang.app.platform

import android.Manifest
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import androidx.core.app.NotificationCompat
import dev.gesang.app.MainActivity
import dev.gesang.app.R

/**
 * Shared generic notification renderer for both UnifiedPush and optional FCM delivery paths.
 *
 * Notifications carry only localized generic copy and an opaque deep-link locator.
 */
internal fun renderGenericNotification(context: Context, locator: PushLocator) {
    synchronized(MessagingEvents.lock) {
        val store = SecureStore(context)
        val account = store.account() ?: return
        val enabled = MessagingStore(context, store).preference(account).enabled
        if (!shouldDisplayNotification(account.ownerId, account.agentId, enabled, locator)) return
        if (
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) !=
                    PackageManager.PERMISSION_GRANTED
        )
            return
        val deepLink = Uri.parse(buildEventDeepLinkUri(locator.eventId))
        val intent =
            Intent(context, MainActivity::class.java)
                .setData(deepLink)
                .putExtra("eventId", locator.eventId)
                .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
        val titleRes =
            when (locator) {
                is PushLocator.GoalLocator -> {
                    intent.putExtra("goalId", locator.goalId)
                    intent.putExtra("agentId", locator.agentId)
                    R.string.notification_title
                }
                is PushLocator.HubLocator -> {
                    intent.putExtra("hubKind", locator.kind.wireName)
                    intent.putExtra("nodeId", locator.nodeId)
                    locator.decisionId?.let { intent.putExtra("decisionId", it) }
                    locator.sessionId?.let { intent.putExtra("sessionId", it) }
                    when (locator.kind) {
                        HubNotificationKind.DECISION_REQUIRED ->
                            R.string.notification_decision_title
                        HubNotificationKind.SESSION_COMPLETED ->
                            R.string.notification_session_done_title
                        HubNotificationKind.SESSION_FAILED ->
                            R.string.notification_session_failed_title
                    }
                }
            }
        val pending =
            PendingIntent.getActivity(
                context,
                locator.eventId.hashCode(),
                intent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
        val notification =
            NotificationCompat.Builder(context, "task_updates")
                .setSmallIcon(R.drawable.ic_notification)
                .setColor(0xFF18181B.toInt())
                .setContentTitle(context.getString(titleRes))
                .setContentText(context.getString(R.string.notification_text))
                .setContentIntent(pending)
                .setAutoCancel(true)
                .setOnlyAlertOnce(true)
                .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
                .build()
        context.getSystemService(NotificationManager::class.java).notify(locator.eventId, 0, notification)
    }
}
