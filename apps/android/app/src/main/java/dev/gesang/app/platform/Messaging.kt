package dev.gesang.app.platform

import android.app.NotificationManager
import android.content.Context
import androidx.core.app.NotificationManagerCompat
import dev.gesang.app.R
import java.util.UUID
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import org.json.JSONObject
import org.unifiedpush.android.connector.INSTANCE_DEFAULT
import org.unifiedpush.android.connector.UnifiedPush

internal enum class PushPhase {
    UNAVAILABLE,
    OFF,
    PERMISSION_REQUIRED,
    REGISTERING,
    SERVER_PENDING,
    REGISTERED,
    REVOCATION_PENDING,
}

internal data class PushPreference(
    val deviceId: String = UUID.randomUUID().toString(),
    val revision: String = UUID.randomUUID().toString(),
    val enabled: Boolean = false,
    val revocationPending: Boolean = false,
    val registeredInstallationId: String? = null,
    val registeredEndpoint: String? = null,
)

/**
 * Provider callbacks carry no credentials and wake only the active account's registration
 * coordinator.
 */
internal object MessagingEvents {
    val lock = Any()
    private val revision = MutableStateFlow(0L)
    val changes = revision.asStateFlow()

    fun changed() {
        revision.value += 1
    }
}

/** Persisted owner preference is separate from OS permission and server acknowledgment. */
internal class MessagingStore(private val context: Context, private val secure: SecureStore) {
    fun provider(): PushProviderKind = PushProviderKind.UNIFIED_PUSH

    fun preference(account: Account): PushPreference =
        synchronized(MessagingEvents.lock) {
            val data = secure.read(recordKey(account)) ?: return@synchronized PushPreference()
            val record = JSONObject(data.toString(Charsets.UTF_8))
            check(record.getInt("version") == 1) { "Unsupported notification preference version." }
            PushPreference(
                record.getString("deviceId"),
                record.getString("revision"),
                record.getBoolean("enabled"),
                record.getBoolean("revocationPending"),
                if (record.isNull("registeredInstallationId")) null
                else record.getString("registeredInstallationId"),
                if (!record.has("registeredEndpoint") || record.isNull("registeredEndpoint")) null
                else record.getString("registeredEndpoint"),
            )
        }

    fun save(account: Account, value: PushPreference) =
        synchronized(MessagingEvents.lock) {
            val record =
                JSONObject()
                    .put("version", 1)
                    .put("deviceId", value.deviceId)
                    .put("revision", value.revision)
                    .put("enabled", value.enabled)
                    .put("revocationPending", value.revocationPending)
                    .put(
                        "registeredInstallationId",
                        value.registeredInstallationId ?: JSONObject.NULL,
                    )
                    .put("registeredEndpoint", value.registeredEndpoint ?: JSONObject.NULL)
            secure.write(recordKey(account), record.toString().toByteArray(Charsets.UTF_8))
        }

    fun disableLocal(account: Account): PushPreference =
        synchronized(MessagingEvents.lock) {
            val previous = preference(account)
            val updated =
                previous.copy(
                    revision = UUID.randomUUID().toString(),
                    enabled = false,
                    revocationPending =
                        previous.enabled ||
                            previous.revocationPending ||
                            previous.registeredInstallationId != null ||
                            previous.registeredEndpoint != null,
                )
            save(account, updated)
            context.getSystemService(NotificationManager::class.java).cancelAll()
            updated
        }

    fun unifiedPushState(): UnifiedPushState =
        synchronized(MessagingEvents.lock) {
            val data = secure.read(UNIFIED_PUSH_STATE_KEY) ?: return@synchronized UnifiedPushState()
            val record = JSONObject(data.toString(Charsets.UTF_8))
            UnifiedPushState(
                endpoint = if (record.isNull("endpoint")) null else record.getString("endpoint"),
                registeredEndpoint =
                    if (record.isNull("registeredEndpoint")) null
                    else record.getString("registeredEndpoint"),
                failedReason =
                    if (record.isNull("failedReason")) null else record.getString("failedReason"),
                lastFailureAtMs =
                    if (record.isNull("lastFailureAtMs")) null
                    else record.getLong("lastFailureAtMs"),
                consecutiveFailures = record.optInt("consecutiveFailures", 0),
            )
        }

    private fun saveUnifiedPushState(state: UnifiedPushState) {
        val record =
            JSONObject()
                .put("endpoint", state.endpoint ?: JSONObject.NULL)
                .put("registeredEndpoint", state.registeredEndpoint ?: JSONObject.NULL)
                .put("failedReason", state.failedReason ?: JSONObject.NULL)
                .put("lastFailureAtMs", state.lastFailureAtMs ?: JSONObject.NULL)
                .put("consecutiveFailures", state.consecutiveFailures)
        secure.write(UNIFIED_PUSH_STATE_KEY, record.toString().toByteArray(Charsets.UTF_8))
    }

    fun unifiedPushEndpoint(): String? = unifiedPushState().endpoint

    fun recordUnifiedPushEndpoint(endpoint: String) =
        synchronized(MessagingEvents.lock) {
            saveUnifiedPushState(applyNewEndpoint(unifiedPushState(), endpoint))
        }

    fun recordUnifiedPushRegistered(endpoint: String) =
        synchronized(MessagingEvents.lock) {
            saveUnifiedPushState(unifiedPushState().copy(registeredEndpoint = endpoint))
        }

    fun recordUnifiedPushFailure(reason: String, nowMs: Long) =
        synchronized(MessagingEvents.lock) {
            saveUnifiedPushState(applyRegistrationFailed(unifiedPushState(), reason, nowMs))
        }

    fun recordUnifiedPushUnregistered() =
        synchronized(MessagingEvents.lock) {
            saveUnifiedPushState(applyUnregistered(unifiedPushState()))
        }

    fun systemPermissionGranted(): Boolean =
        NotificationManagerCompat.from(context).areNotificationsEnabled()

    fun hasUnifiedPushDistributor(): Boolean = UnifiedPush.getDistributors(context).isNotEmpty()

    fun registerUnifiedPush(force: Boolean = false): Boolean {
        val currentState = unifiedPushState()
        if (!force && !canAutoRetryRegistration(currentState, System.currentTimeMillis())) {
            return false
        }
        val distributor =
            UnifiedPush.getAckDistributor(context)
                ?: UnifiedPush.getSavedDistributor(context)
                ?: run {
                    val distributors = UnifiedPush.getDistributors(context)
                    val selected = distributors.firstOrNull() ?: return false
                    UnifiedPush.saveDistributor(context, selected)
                    selected
                }
        if (distributor.isBlank()) return false
        UnifiedPush.register(
            context,
            instance = INSTANCE_DEFAULT,
            messageForDistributor = context.getString(R.string.app_name),
        )
        return true
    }

    fun stopProvider() {
        UnifiedPush.unregister(context, INSTANCE_DEFAULT)
        recordUnifiedPushUnregistered()
    }

    private fun recordKey(account: Account): String =
        accountRecordKey(account.endpoint, account.ownerId, "notifications")

    private companion object {
        const val UNIFIED_PUSH_STATE_KEY = "unified_push_state"
    }
}
