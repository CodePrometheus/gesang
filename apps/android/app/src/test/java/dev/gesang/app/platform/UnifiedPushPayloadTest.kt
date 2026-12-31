package dev.gesang.app.platform

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class UnifiedPushPayloadTest {
    private val eventId = "11111111-2222-4333-8444-555555555555"
    private val agentId = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"
    private val otherAgentId = "99999999-bbbb-4ccc-8ddd-eeeeeeeeeeee"

    @Test
    fun parsesValidV1LocatorPayload() {
        val raw =
            """{"version":1,"eventId":"$eventId","agentId":"$agentId","goalId":"goal-42"}"""
                .toByteArray(Charsets.UTF_8)
        val locator = parsePushLocator(raw)
        assertNotNull(locator)
        assertEquals(
            PushLocator.GoalLocator(1, eventId, agentId, "goal-42"),
            locator,
        )
    }

    @Test
    fun ignoresUnknownExtraFieldsForForwardCompatAndPrivacy() {
        val raw =
            """
            {
              "version": 1,
              "eventId": "$eventId",
              "agentId": "$agentId",
              "goalId": "goal-7",
              "title": "sensitive title ignored",
              "body": "secret chat body ignored",
              "meta": {"nested": [true, false, null, 42, 3.14e-2, "ignored"]},
              "extraFlag": true
            }
            """
                .trimIndent()
                .toByteArray(Charsets.UTF_8)
        val locator = parsePushLocator(raw)
        assertEquals(PushLocator.GoalLocator(1, eventId, agentId, "goal-7"), locator)
    }

    @Test
    fun rejectsMalformedUnsupportedVersionMissingFieldsAndInvalidIds() {
        val invalidPayloads =
            listOf(
                "",
                "not-json",
                "[]",
                """{"version":2,"eventId":"$eventId","agentId":"$agentId","goalId":"g1"}""",
                """{"version":1.0,"eventId":"$eventId","agentId":"$agentId","goalId":"g1"}""",
                """{"version":"1","eventId":"$eventId","agentId":"$agentId","goalId":"g1"}""",
                """{"eventId":"$eventId","agentId":"$agentId","goalId":"g1"}""",
                """{"version":1,"agentId":"$agentId","goalId":"g1"}""",
                """{"version":1,"eventId":"$eventId","goalId":"g1"}""",
                """{"version":1,"eventId":"$eventId","agentId":"$agentId"}""",
                """{"version":1,"eventId":"not-a-uuid","agentId":"$agentId","goalId":"g1"}""",
                """{"version":1,"eventId":"$eventId","agentId":"not-a-uuid","goalId":"g1"}""",
                """{"version":1,"eventId":"$eventId","agentId":"$agentId","goalId":"   "}""",
                """{"version":1,"eventId":"$eventId","eventId":"$eventId","agentId":"$agentId","goalId":"g1"}""",
                """{"version":1,"eventId":"$eventId","agentId":"$agentId","goalId":"g1"} trailing""",
                """{"version":1,"eventId":"$eventId","agentId":"$agentId","goalId":"g1",}""",
            )
        for (sample in invalidPayloads) {
            assertNull("Expected rejection for: $sample", parsePushLocator(sample.toByteArray(Charsets.UTF_8)))
        }
        assertNull(parsePushLocator(byteArrayOf(0xFF.toByte(), 0xFE.toByte(), 0xFD.toByte())))
    }

    @Test
    fun enforcesActiveAccountOwnershipBeforeDisplay() {
        val goalLocator = PushLocator.GoalLocator(1, eventId, agentId, "goal-1")
        assertTrue(shouldDisplayNotification("owner-1", agentId, true, goalLocator))
        assertFalse(shouldDisplayNotification(null, agentId, true, goalLocator))
        assertFalse(shouldDisplayNotification("owner-1", otherAgentId, true, goalLocator))
        assertFalse(shouldDisplayNotification("owner-1", agentId, false, goalLocator))

        val hubLocator =
            PushLocator.HubLocator(
                version = 1,
                eventId = eventId,
                kind = HubNotificationKind.DECISION_REQUIRED,
                nodeId = otherAgentId,
                decisionId = eventId,
                sessionId = "claude:run-1",
            )
        assertTrue(shouldDisplayNotification("owner-1", agentId, true, hubLocator))
        assertFalse(shouldDisplayNotification(null, agentId, true, hubLocator))
        assertFalse(shouldDisplayNotification("owner-1", agentId, false, hubLocator))
    }

    @Test
    fun parsesValidHubLocatorsAndRejectsInvalidOnes() {
        val nodeId = "22222222-3333-4444-8555-666666666666"
        val decisionId = "33333333-4444-4555-8666-777777777777"
        val decisionPayload =
            """{"version":1,"eventId":"$eventId","kind":"decision_required","nodeId":"$nodeId","decisionId":"$decisionId","sessionId":"orca:chat-1"}"""
                .toByteArray(Charsets.UTF_8)
        assertEquals(
            PushLocator.HubLocator(
                version = 1,
                eventId = eventId,
                kind = HubNotificationKind.DECISION_REQUIRED,
                nodeId = nodeId,
                decisionId = decisionId,
                sessionId = "orca:chat-1",
            ),
            parsePushLocator(decisionPayload),
        )

        val donePayload =
            """{"version":1,"eventId":"$eventId","kind":"session_completed","nodeId":"$nodeId","decisionId":null,"sessionId":"claude:s1"}"""
                .toByteArray(Charsets.UTF_8)
        assertEquals(
            PushLocator.HubLocator(
                version = 1,
                eventId = eventId,
                kind = HubNotificationKind.SESSION_COMPLETED,
                nodeId = nodeId,
                decisionId = null,
                sessionId = "claude:s1",
            ),
            parsePushLocator(donePayload),
        )

        val failedPayload =
            """{"version":1,"eventId":"$eventId","kind":"session_failed","nodeId":"$nodeId","decisionId":null,"sessionId":null}"""
                .toByteArray(Charsets.UTF_8)
        assertEquals(
            PushLocator.HubLocator(
                version = 1,
                eventId = eventId,
                kind = HubNotificationKind.SESSION_FAILED,
                nodeId = nodeId,
                decisionId = null,
                sessionId = null,
            ),
            parsePushLocator(failedPayload),
        )

        val invalidHub =
            listOf(
                """{"version":1,"eventId":"$eventId","kind":"unknown_kind","nodeId":"$nodeId"}""",
                """{"version":1,"eventId":"$eventId","kind":"decision_required","nodeId":"not-uuid"}""",
                """{"version":1,"eventId":"$eventId","kind":"decision_required","nodeId":"$nodeId","decisionId":"bad-uuid"}""",
                """{"version":1,"eventId":"$eventId","kind":"session_completed","nodeId":"$nodeId","sessionId":"  "}""",
            )
        for (sample in invalidHub) {
            assertNull("Expected rejection for: $sample", parsePushLocator(sample.toByteArray(Charsets.UTF_8)))
        }
    }

    @Test
    fun buildsExpectedEventDeepLinkUri() {
        assertEquals("dev.gesang.app://event/$eventId", buildEventDeepLinkUri(eventId))
        assertEquals("dev.gesang.app://event/a%2Fb%20c", buildEventDeepLinkUri("a/b c"))
    }

    @Test
    fun validatesUnifiedPushEndpoints() {
        assertEquals(
            "https://ntfy.example/upXYZ?up=1",
            validateUnifiedPushEndpoint("https://ntfy.example/upXYZ?up=1", allowInsecureLocal = false),
        )
        assertNull(validateUnifiedPushEndpoint("http://ntfy.example/upXYZ", allowInsecureLocal = false))
        assertNull(validateUnifiedPushEndpoint("http://127.0.0.1:8085/up1", allowInsecureLocal = false))
        assertEquals(
            "http://127.0.0.1:8085/up1?up=1",
            validateUnifiedPushEndpoint("http://127.0.0.1:8085/up1?up=1", allowInsecureLocal = true),
        )
        assertNull(validateUnifiedPushEndpoint("https://user:pass@ntfy.example/up1", allowInsecureLocal = false))
        assertNull(validateUnifiedPushEndpoint("https://ntfy.example/up1#frag", allowInsecureLocal = false))
    }

    @Test
    fun tracksRegistrationStateTransitionsAndPreventsTightRetryLoops() {
        val initial = UnifiedPushState()
        assertTrue(canAutoRetryRegistration(initial, nowMs = 1_000L))

        val withEndpoint = applyNewEndpoint(initial, "https://ntfy.example/up1")
        assertEquals("https://ntfy.example/up1", withEndpoint.endpoint)
        assertNull(withEndpoint.failedReason)
        assertEquals(0, withEndpoint.consecutiveFailures)

        val registered = withEndpoint.copy(registeredEndpoint = "https://ntfy.example/up1")
        val failedOnce = applyRegistrationFailed(registered, "NETWORK", nowMs = 10_000L)
        assertNull(failedOnce.registeredEndpoint)
        assertEquals("NETWORK", failedOnce.failedReason)
        assertEquals(1, failedOnce.consecutiveFailures)
        assertFalse(canAutoRetryRegistration(failedOnce, nowMs = 20_000L, baseBackoffMs = 30_000L))
        assertTrue(canAutoRetryRegistration(failedOnce, nowMs = 40_000L, baseBackoffMs = 30_000L))

        val failedTwice = applyRegistrationFailed(failedOnce, "NETWORK", nowMs = 40_000L)
        assertEquals(2, failedTwice.consecutiveFailures)
        assertFalse(canAutoRetryRegistration(failedTwice, nowMs = 70_000L, baseBackoffMs = 30_000L))
        assertTrue(canAutoRetryRegistration(failedTwice, nowMs = 100_000L, baseBackoffMs = 30_000L))

        val actionRequired = applyRegistrationFailed(withEndpoint, "ACTION_REQUIRED", nowMs = 10_000L)
        assertFalse(canAutoRetryRegistration(actionRequired, nowMs = 10_000_000L))

        val vapidRequired = applyRegistrationFailed(withEndpoint, "VAPID_REQUIRED", nowMs = 10_000L)
        assertFalse(canAutoRetryRegistration(vapidRequired, nowMs = 10_000_000L))

        val resetByNewEndpoint = applyNewEndpoint(failedTwice, "https://ntfy.example/up2")
        assertEquals("https://ntfy.example/up2", resetByNewEndpoint.endpoint)
        assertNull(resetByNewEndpoint.failedReason)
        assertEquals(0, resetByNewEndpoint.consecutiveFailures)

        val unregistered = applyUnregistered(registered)
        assertNull(unregistered.endpoint)
        assertNull(unregistered.registeredEndpoint)
        assertNull(unregistered.failedReason)
        assertEquals(0, unregistered.consecutiveFailures)
    }

    @Test
    fun selectsUnifiedPushByDefault() {
        assertEquals(PushProviderKind.UNIFIED_PUSH, defaultPushProvider())
    }

    @Test
    fun syncDecisionNeverUploadsStaleEndpointWhenRegistrationFailed() {
        val staleEndpoint = "https://ntfy.example/stale"
        val failedWithStaleEndpoint =
            applyRegistrationFailed(
                UnifiedPushState(endpoint = staleEndpoint, registeredEndpoint = staleEndpoint),
                reason = "NETWORK",
                nowMs = 1_000L,
            )
        assertEquals(staleEndpoint, failedWithStaleEndpoint.endpoint)
        assertEquals(
            UnifiedPushSyncDecision.RegistrationFailed,
            resolveUnifiedPushSync(
                state = failedWithStaleEndpoint,
                hasDistributor = true,
                online = true,
            ),
        )
        assertEquals(
            UnifiedPushSyncDecision.RegistrationFailed,
            resolveUnifiedPushSync(
                state = applyRegistrationFailed(
                    UnifiedPushState(endpoint = staleEndpoint),
                    reason = "INVALID_ENDPOINT",
                    nowMs = 2_000L,
                ),
                hasDistributor = true,
                online = true,
            ),
        )

        val recovered = applyNewEndpoint(failedWithStaleEndpoint, "https://ntfy.example/fresh")
        assertEquals(
            UnifiedPushSyncDecision.Register("https://ntfy.example/fresh"),
            resolveUnifiedPushSync(state = recovered, hasDistributor = true, online = true),
        )
        assertEquals(
            UnifiedPushSyncDecision.Waiting,
            resolveUnifiedPushSync(state = recovered, hasDistributor = true, online = false),
        )
        assertEquals(
            UnifiedPushSyncDecision.DistributorMissing,
            resolveUnifiedPushSync(
                state = UnifiedPushState(),
                hasDistributor = false,
                online = true,
            ),
        )
        assertEquals(
            UnifiedPushSyncDecision.Waiting,
            resolveUnifiedPushSync(
                state = UnifiedPushState(),
                hasDistributor = true,
                online = true,
            ),
        )
    }

    @Test
    fun skipsDeeplyNestedUnknownFieldsWithoutStackOverflow() {
        val depth = 10_000
        val deepArray = "[".repeat(depth) + "]".repeat(depth)
        val arrayPayload =
            """{"version":1,"eventId":"$eventId","agentId":"$agentId","goalId":"goal-deep","extra":$deepArray}"""
                .toByteArray(Charsets.UTF_8)
        assertEquals(
            PushLocator.GoalLocator(1, eventId, agentId, "goal-deep"),
            parsePushLocator(arrayPayload),
        )

        val deepObject = "{\"k\":".repeat(depth) + "null" + "}".repeat(depth)
        val objectPayload =
            """{"version":1,"eventId":"$eventId","agentId":"$agentId","goalId":"goal-obj","extra":$deepObject}"""
                .toByteArray(Charsets.UTF_8)
        assertEquals(
            PushLocator.GoalLocator(1, eventId, agentId, "goal-obj"),
            parsePushLocator(objectPayload),
        )

        val unbalancedPayload =
            """{"version":1,"eventId":"$eventId","agentId":"$agentId","goalId":"goal-bad","extra":${"[".repeat(depth)}}"""
                .toByteArray(Charsets.UTF_8)
        assertNull(parsePushLocator(unbalancedPayload))

        val trailingCommaNested =
            """{"version":1,"eventId":"$eventId","agentId":"$agentId","goalId":"goal-bad","extra":{"a":[1,]}}"""
                .toByteArray(Charsets.UTF_8)
        assertNull(parsePushLocator(trailingCommaNested))
    }
}
