package dev.gesang.app.platform

import java.net.URI
import java.net.URLEncoder
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction
import java.nio.charset.StandardCharsets
import java.util.UUID

/** Active push transport for the lightweight cloud-only build. */
internal enum class PushProviderKind {
    UNIFIED_PUSH,
}

/** Multi-host push notification classification sent as an opaque locator. */
internal enum class HubNotificationKind(val wireName: String) {
    DECISION_REQUIRED("decision_required"),
    SESSION_COMPLETED("session_completed"),
    SESSION_FAILED("session_failed");

    companion object {
        fun parse(raw: String): HubNotificationKind? =
            when (raw) {
                DECISION_REQUIRED.wireName -> DECISION_REQUIRED
                SESSION_COMPLETED.wireName -> SESSION_COMPLETED
                SESSION_FAILED.wireName -> SESSION_FAILED
                else -> null
            }
    }
}

/** Opaque locator parsed from a UnifiedPush message; never carries content or credentials. */
internal sealed interface PushLocator {
    val version: Int
    val eventId: String

    /** Legacy cloud agent goal transition locator. */
    data class GoalLocator(
        override val version: Int,
        override val eventId: String,
        val agentId: String,
        val goalId: String,
    ) : PushLocator

    /** Multi-host hub notification locator. */
    data class HubLocator(
        override val version: Int,
        override val eventId: String,
        val kind: HubNotificationKind,
        val nodeId: String,
        val decisionId: String?,
        val sessionId: String?,
    ) : PushLocator
}

/** Local UnifiedPush registration state used to coordinate retries without tight loops. */
internal data class UnifiedPushState(
    val endpoint: String? = null,
    val registeredEndpoint: String? = null,
    val failedReason: String? = null,
    val lastFailureAtMs: Long? = null,
    val consecutiveFailures: Int = 0,
)

/** Decision produced before uploading a UnifiedPush endpoint to the server. */
internal sealed interface UnifiedPushSyncDecision {
    /** Upload the validated endpoint to the server. */
    data class Register(val endpoint: String) : UnifiedPushSyncDecision

    /** Surface registration failure; never upload a stale endpoint while a failure is active. */
    data object RegistrationFailed : UnifiedPushSyncDecision

    /** No distributor is installed on this device. */
    data object DistributorMissing : UnifiedPushSyncDecision

    /** Wait for the distributor callback or an online connection without reporting an error. */
    data object Waiting : UnifiedPushSyncDecision
}

/**
 * Decide how to reconcile local UnifiedPush state with the server.
 *
 * Checking `failedReason` before `endpoint` prevents re-uploading a stale endpoint after a
 * subsequent `onRegistrationFailed` callback.
 */
internal fun resolveUnifiedPushSync(
    state: UnifiedPushState,
    hasDistributor: Boolean,
    online: Boolean,
): UnifiedPushSyncDecision =
    when {
        state.failedReason != null -> UnifiedPushSyncDecision.RegistrationFailed
        state.endpoint == null ->
            if (!hasDistributor) UnifiedPushSyncDecision.DistributorMissing
            else UnifiedPushSyncDecision.Waiting
        !online -> UnifiedPushSyncDecision.Waiting
        else -> UnifiedPushSyncDecision.Register(state.endpoint)
    }

/** Always uses UnifiedPush in the zero-GMS cloud-only build. */
internal fun defaultPushProvider(): PushProviderKind = PushProviderKind.UNIFIED_PUSH

/** Determine whether a parsed locator belongs to the active signed-in account with alerts on. */
internal fun shouldDisplayNotification(
    activeOwnerId: String?,
    activeAgentId: String?,
    notificationsEnabled: Boolean,
    locator: PushLocator,
): Boolean =
    when (locator) {
        is PushLocator.GoalLocator ->
            activeOwnerId != null && notificationsEnabled && activeAgentId == locator.agentId
        is PushLocator.HubLocator ->
            activeOwnerId != null && notificationsEnabled
    }

/** Build the deep-link URI used when tapping a generic task update notification. */
internal fun buildEventDeepLinkUri(eventId: String): String {
    val trimmed = eventId.trim()
    require(trimmed.isNotEmpty()) { "eventId must not be blank" }
    val encoded = URLEncoder.encode(trimmed, StandardCharsets.UTF_8.name()).replace("+", "%20")
    return "dev.gesang.app://event/$encoded"
}

/** Validate a UnifiedPush endpoint before persisting or sending it to the server. */
internal fun validateUnifiedPushEndpoint(raw: String, allowInsecureLocal: Boolean): String? {
    val trimmed = raw.trim()
    if (trimmed.isEmpty()) return null
    val uri =
        try {
            URI(trimmed)
        } catch (_: IllegalArgumentException) {
            return null
        }
    val scheme = uri.scheme?.lowercase() ?: return null
    val host = uri.host?.lowercase() ?: return null
    val isLocal = host == "localhost" || host == "127.0.0.1" || host == "::1" || host == "[::1]" || host == "10.0.2.2"
    val schemeOk = scheme == "https" || (allowInsecureLocal && isLocal && scheme == "http")
    if (!schemeOk || uri.rawUserInfo != null || uri.rawFragment != null) return null
    return trimmed
}

/** Transition state when the distributor reports a new endpoint. */
internal fun applyNewEndpoint(state: UnifiedPushState, endpoint: String): UnifiedPushState =
    state.copy(
        endpoint = endpoint,
        failedReason = null,
        lastFailureAtMs = null,
        consecutiveFailures = 0,
    )

/** Transition state when the distributor unregisters this app. */
internal fun applyUnregistered(state: UnifiedPushState): UnifiedPushState =
    state.copy(
        endpoint = null,
        registeredEndpoint = null,
        failedReason = null,
        lastFailureAtMs = null,
        consecutiveFailures = 0,
    )

/** Transition state when distributor registration fails. */
internal fun applyRegistrationFailed(
    state: UnifiedPushState,
    reason: String,
    nowMs: Long,
): UnifiedPushState =
    state.copy(
        registeredEndpoint = null,
        failedReason = reason,
        lastFailureAtMs = nowMs,
        consecutiveFailures = state.consecutiveFailures + 1,
    )

/** Decide whether an automatic registration attempt is safe without causing a tight retry loop. */
internal fun canAutoRetryRegistration(
    state: UnifiedPushState,
    nowMs: Long,
    baseBackoffMs: Long = 30_000L,
    maxBackoffMs: Long = 300_000L,
): Boolean {
    val reason = state.failedReason ?: return true
    if (reason == "ACTION_REQUIRED" || reason == "VAPID_REQUIRED") return false
    val lastFailure = state.lastFailureAtMs ?: return true
    val shift = (state.consecutiveFailures - 1).coerceIn(0, 10)
    val delay = (baseBackoffMs shl shift).coerceAtMost(maxBackoffMs)
    return nowMs - lastFailure >= delay
}

/**
 * Parse a version-1 UnifiedPush opaque locator JSON object strictly.
 *
 * Unknown fields are skipped without storing, logging, or exposing their values, preserving the
 * privacy boundary even if an unexpected payload arrives. Malformed JSON, duplicate required keys,
 * non-v1 versions, and invalid identifiers are rejected with `null`.
 */
internal fun parsePushLocator(raw: ByteArray): PushLocator? {
    if (raw.isEmpty()) return null
    val text =
        try {
            StandardCharsets.UTF_8.newDecoder()
                .onMalformedInput(CodingErrorAction.REPORT)
                .onUnmappableCharacter(CodingErrorAction.REPORT)
                .decode(ByteBuffer.wrap(raw))
                .toString()
        } catch (_: CharacterCodingException) {
            return null
        }
    return try {
        val reader = StrictJsonReader(text)
        reader.skipWhitespace()
        if (!reader.consume('{')) return null
        var version: Int? = null
        var eventId: String? = null
        var agentId: String? = null
        var goalId: String? = null
        var kind: String? = null
        var nodeId: String? = null
        var decisionId: String? = null
        var sessionId: String? = null
        val seenKeys = HashSet<String>()
        reader.skipWhitespace()
        if (!reader.consume('}')) {
            while (true) {
                reader.skipWhitespace()
                val key = reader.readString() ?: return null
                if (!seenKeys.add(key)) return null
                reader.skipWhitespace()
                if (!reader.consume(':')) return null
                reader.skipWhitespace()
                when (key) {
                    "version" -> {
                        val parsed = reader.readInt() ?: return null
                        version = parsed
                    }
                    "eventId" -> {
                        val parsed = reader.readString() ?: return null
                        eventId = parsed
                    }
                    "agentId" -> {
                        val parsed = reader.readString() ?: return null
                        agentId = parsed
                    }
                    "goalId" -> {
                        val parsed = reader.readString() ?: return null
                        goalId = parsed
                    }
                    "kind" -> {
                        val parsed = reader.readString() ?: return null
                        kind = parsed
                    }
                    "nodeId" -> {
                        val parsed = reader.readString() ?: return null
                        nodeId = parsed
                    }
                    "decisionId" -> {
                        if (!reader.consumeNull()) {
                            val parsed = reader.readString() ?: return null
                            decisionId = parsed
                        }
                    }
                    "sessionId" -> {
                        if (!reader.consumeNull()) {
                            val parsed = reader.readString() ?: return null
                            sessionId = parsed
                        }
                    }
                    else -> {
                        if (!reader.skipValue()) return null
                    }
                }
                reader.skipWhitespace()
                if (reader.consume('}')) break
                if (!reader.consume(',')) return null
            }
        }
        reader.skipWhitespace()
        if (!reader.isAtEnd()) return null
        if (version != 1) return null
        val validEventId = eventId?.takeIf(::isCanonicalUuid) ?: return null
        if (kind != null) {
            val validKind = HubNotificationKind.parse(kind!!) ?: return null
            val validNodeId = nodeId?.takeIf(::isCanonicalUuid) ?: return null
            val validDecisionId =
                if (decisionId != null) {
                    decisionId!!.takeIf(::isCanonicalUuid) ?: return null
                } else {
                    null
                }
            val validSessionId =
                if (sessionId != null) {
                    sessionId!!.takeIf { it.isNotBlank() } ?: return null
                } else {
                    null
                }
            PushLocator.HubLocator(
                version = 1,
                eventId = validEventId,
                kind = validKind,
                nodeId = validNodeId,
                decisionId = validDecisionId,
                sessionId = validSessionId,
            )
        } else {
            val validAgentId = agentId?.takeIf(::isCanonicalUuid) ?: return null
            val validGoalId = goalId?.takeIf { it.isNotBlank() } ?: return null
            PushLocator.GoalLocator(
                version = 1,
                eventId = validEventId,
                agentId = validAgentId,
                goalId = validGoalId,
            )
        }
    } catch (_: Exception) {
        null
    }
}

private fun isCanonicalUuid(value: String): Boolean =
    try {
        UUID.fromString(value).toString().equals(value, ignoreCase = true)
    } catch (_: IllegalArgumentException) {
        false
    }

private class StrictJsonReader(private val input: String) {
    private var index = 0

    fun isAtEnd(): Boolean = index >= input.length

    fun skipWhitespace() {
        while (index < input.length && input[index] in " \t\r\n") {
            index += 1
        }
    }

    fun consume(expected: Char): Boolean {
        if (index < input.length && input[index] == expected) {
            index += 1
            return true
        }
        return false
    }

    fun consumeNull(): Boolean = matchLiteral("null")

    fun readString(): String? {
        if (!consume('"')) return null
        val builder = StringBuilder()
        while (index < input.length) {
            val ch = input[index]
            index += 1
            when {
                ch == '"' -> return builder.toString()
                ch == '\\' -> {
                    if (index >= input.length) return null
                    val esc = input[index]
                    index += 1
                    when (esc) {
                        '"', '\\', '/' -> builder.append(esc)
                        'b' -> builder.append('\b')
                        'f' -> builder.append('\u000C')
                        'n' -> builder.append('\n')
                        'r' -> builder.append('\r')
                        't' -> builder.append('\t')
                        'u' -> {
                            if (index + 4 > input.length) return null
                            val hex = input.substring(index, index + 4)
                            val code = hex.toIntOrNull(16) ?: return null
                            builder.append(code.toChar())
                            index += 4
                        }
                        else -> return null
                    }
                }
                ch.code < 0x20 -> return null
                else -> builder.append(ch)
            }
        }
        return null
    }

    fun readInt(): Int? {
        val start = index
        if (index < input.length && input[index] == '-') index += 1
        if (index >= input.length || !input[index].isDigit()) return null
        if (input[index] == '0') {
            index += 1
        } else {
            while (index < input.length && input[index].isDigit()) index += 1
        }
        if (index < input.length && (input[index] == '.' || input[index] == 'e' || input[index] == 'E')) {
            return null
        }
        return input.substring(start, index).toIntOrNull()
    }

    private enum class ContainerFrame {
        OBJECT,
        ARRAY,
    }

    fun skipValue(): Boolean {
        val stack = ArrayDeque<ContainerFrame>()
        var expectingValue = true
        while (true) {
            skipWhitespace()
            if (expectingValue) {
                if (index >= input.length) return false
                when (input[index]) {
                    '"' -> {
                        if (readString() == null) return false
                        expectingValue = false
                    }
                    '{' -> {
                        index += 1
                        skipWhitespace()
                        if (consume('}')) {
                            expectingValue = false
                        } else {
                            if (readString() == null) return false
                            skipWhitespace()
                            if (!consume(':')) return false
                            stack.addLast(ContainerFrame.OBJECT)
                            expectingValue = true
                        }
                    }
                    '[' -> {
                        index += 1
                        skipWhitespace()
                        if (consume(']')) {
                            expectingValue = false
                        } else {
                            stack.addLast(ContainerFrame.ARRAY)
                            expectingValue = true
                        }
                    }
                    't' -> {
                        if (!matchLiteral("true")) return false
                        expectingValue = false
                    }
                    'f' -> {
                        if (!matchLiteral("false")) return false
                        expectingValue = false
                    }
                    'n' -> {
                        if (!matchLiteral("null")) return false
                        expectingValue = false
                    }
                    '-', in '0'..'9' -> {
                        if (!skipNumber()) return false
                        expectingValue = false
                    }
                    else -> return false
                }
            } else {
                if (stack.isEmpty()) return true
                when (stack.last()) {
                    ContainerFrame.OBJECT -> {
                        when {
                            consume('}') -> stack.removeLast()
                            consume(',') -> {
                                skipWhitespace()
                                if (readString() == null) return false
                                skipWhitespace()
                                if (!consume(':')) return false
                                expectingValue = true
                            }
                            else -> return false
                        }
                    }
                    ContainerFrame.ARRAY -> {
                        when {
                            consume(']') -> stack.removeLast()
                            consume(',') -> expectingValue = true
                            else -> return false
                        }
                    }
                }
            }
        }
    }

    private fun matchLiteral(literal: String): Boolean {
        if (!input.startsWith(literal, index)) return false
        index += literal.length
        return true
    }

    private fun skipNumber(): Boolean {
        if (index < input.length && input[index] == '-') index += 1
        if (index >= input.length || !input[index].isDigit()) return false
        if (input[index] == '0') {
            index += 1
        } else {
            while (index < input.length && input[index].isDigit()) index += 1
        }
        if (index < input.length && input[index] == '.') {
            index += 1
            if (index >= input.length || !input[index].isDigit()) return false
            while (index < input.length && input[index].isDigit()) index += 1
        }
        if (index < input.length && (input[index] == 'e' || input[index] == 'E')) {
            index += 1
            if (index < input.length && (input[index] == '+' || input[index] == '-')) index += 1
            if (index >= input.length || !input[index].isDigit()) return false
            while (index < input.length && input[index].isDigit()) index += 1
        }
        return true
    }
}
