package dev.gesang.app.platform

import dev.gesang.app.BuildConfig
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.INSTANCE_DEFAULT
import org.unifiedpush.android.connector.PushService as ConnectorPushService
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage

/**
 * Non-exported UnifiedPush v3 connector service receiving distributor events.
 *
 * Payloads are parsed strictly as opaque version-1 locators; no chat content, titles, tool output,
 * or credentials are read, logged, persisted, or rendered.
 */
class UnifiedPushReceiverService : ConnectorPushService() {
    override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) {
        if (instance != INSTANCE_DEFAULT) return
        val validated =
            validateUnifiedPushEndpoint(endpoint.url, allowInsecureLocal = BuildConfig.DEBUG)
        synchronized(MessagingEvents.lock) {
            val messaging = MessagingStore(this, SecureStore(this))
            if (validated != null) {
                messaging.recordUnifiedPushEndpoint(validated)
            } else {
                messaging.recordUnifiedPushFailure(INVALID_ENDPOINT_REASON, System.currentTimeMillis())
            }
            MessagingEvents.changed()
        }
    }

    override fun onMessage(message: PushMessage, instance: String) {
        if (instance != INSTANCE_DEFAULT) return
        val locator = parsePushLocator(message.content) ?: return
        renderGenericNotification(this, locator)
    }

    override fun onRegistrationFailed(reason: FailedReason, instance: String) {
        if (instance != INSTANCE_DEFAULT) return
        synchronized(MessagingEvents.lock) {
            val messaging = MessagingStore(this, SecureStore(this))
            messaging.recordUnifiedPushFailure(reason.name, System.currentTimeMillis())
            MessagingEvents.changed()
        }
    }

    override fun onUnregistered(instance: String) {
        if (instance != INSTANCE_DEFAULT) return
        synchronized(MessagingEvents.lock) {
            val messaging = MessagingStore(this, SecureStore(this))
            messaging.recordUnifiedPushUnregistered()
            MessagingEvents.changed()
        }
    }

    private companion object {
        const val INVALID_ENDPOINT_REASON = "INVALID_ENDPOINT"
    }
}
