package dev.gesang.app

import android.graphics.Bitmap
import android.graphics.Color
import android.os.ParcelFileDescriptor
import android.view.WindowManager
import android.view.accessibility.AccessibilityNodeInfo
import android.view.inspector.WindowInspector
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.lifecycle.ViewModelProvider
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.filters.SdkSuppress
import androidx.test.platform.app.InstrumentationRegistry
import com.google.android.apps.common.testing.accessibility.framework.integrations.espresso.AccessibilityValidator
import dev.gesang.app.ui.GesangApp
import dev.gesang.app.ui.theme.GesangTheme
import dev.gesang.nativeclient.*
import java.io.File
import org.junit.Test
import org.junit.runner.RunWith

/**
 * Visual fixtures exercise product composables across Light and Dark themes without requiring
 * authentication or cloud execution.
 */
@RunWith(AndroidJUnit4::class)
@SdkSuppress(minSdkVersion = 34)
class VisualStateTest {
    @Test fun lightMultiHostInboxFleetSettingsAndPermissionPassAccessibility() = render(false)

    @Test fun darkMultiHostInboxFleetSettingsAndPermissionPassAccessibility() = render(true)

    private fun render(dark: Boolean) {
        ActivityScenario.launch(ComponentActivity::class.java).use { scenario ->
            lateinit var activity: ComponentActivity
            scenario.onActivity { current ->
                activity = current
                val bar =
                    if (dark) SystemBarStyle.dark(Color.TRANSPARENT)
                    else SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT)
                activity.enableEdgeToEdge(statusBarStyle = bar, navigationBarStyle = bar)
                activity.window.setSoftInputMode(
                    WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_HIDDEN
                )
                val model = ViewModelProvider(activity)[AppViewModel::class.java]
                activity.setContent {
                    var state by remember { mutableStateOf(fixture()) }
                    GesangTheme(darkTheme = dark) {
                        GesangApp(
                            state = state,
                            model = model,
                            onSelectTab = { tab -> state = state.copy(selectedTab = tab) },
                            onSelectMemorySegment = { seg ->
                                state = state.copy(memorySegment = seg)
                            },
                        )
                    }
                }
            }
            waitForIdle()
            checkAccessibility(scenario)
            capture("fixture-inbox-${if (dark) "dark" else "light"}")

            click(activity.getString(R.string.tab_fleet))
            checkAccessibility(scenario)
            capture("fixture-fleet-${if (dark) "dark" else "light"}")

            click(activity.getString(R.string.tab_memory))
            checkAccessibility(scenario)
            capture("fixture-memory-rules-${if (dark) "dark" else "light"}")

            click(activity.getString(R.string.memory_segment_lineage))
            checkAccessibility(scenario)
            capture("fixture-memory-lineage-${if (dark) "dark" else "light"}")

            click(activity.getString(R.string.tab_settings))
            checkAccessibility(scenario)
            capture("fixture-settings-${if (dark) "dark" else "light"}")

            click(activity.getString(R.string.permission_title))
            checkAccessibility(scenario)
            capture("fixture-permission-${if (dark) "dark" else "light"}")
        }
    }

    private fun checkAccessibility(scenario: ActivityScenario<ComponentActivity>) {
        waitForIdle()
        scenario.onActivity {
            val validator = AccessibilityValidator().setRunChecksFromRootView(true)
            WindowInspector.getGlobalWindowViews().filter { it.isShown }.forEach(validator::check)
        }
    }

    private fun waitForIdle() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        instrumentation.waitForIdleSync()
        instrumentation.uiAutomation.waitForIdle(100L, 5_000L)
    }

    private fun click(label: String) {
        val automation = InstrumentationRegistry.getInstrumentation().uiAutomation
        var scrollAttempts = 0
        repeat(25) {
            waitForIdle()
            val root = automation.rootInActiveWindow
            if (root != null) {
                val nodes = ArrayDeque<AccessibilityNodeInfo>()
                nodes.add(root)
                var scrollable: AccessibilityNodeInfo? = null
                while (nodes.isNotEmpty()) {
                    val node = nodes.removeFirst()
                    if (node.isVisibleToUser && node.isScrollable && scrollable == null) {
                        scrollable = node
                    }
                    if (
                        node.isVisibleToUser &&
                            (node.text?.toString() == label ||
                                node.contentDescription?.toString() == label)
                    ) {
                        var clickable: AccessibilityNodeInfo? = node
                        while (clickable != null && !clickable.isClickable) {
                            clickable = clickable.parent
                        }
                        if (clickable?.performAction(AccessibilityNodeInfo.ACTION_CLICK) == true) {
                            waitForIdle()
                            return
                        }
                    }
                    for (index in 0 until node.childCount) node.getChild(index)?.let(nodes::add)
                }
                if (scrollAttempts < 4 && scrollable != null) {
                    scrollAttempts++
                    scrollable.performAction(AccessibilityNodeInfo.ACTION_SCROLL_FORWARD)
                }
            }
            Thread.sleep(100L)
        }
        error("The labeled control was not found: $label")
    }

    private fun capture(name: String) {
        waitForIdle()
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val bitmap = requireNotNull(instrumentation.uiAutomation.takeScreenshot())
        val destination = File(instrumentation.targetContext.filesDir, "$name.png")
        destination.outputStream().use { bitmap.compress(Bitmap.CompressFormat.PNG, 100, it) }
        val pfd =
            instrumentation.uiAutomation.executeShellCommand(
                "sh -c 'mkdir -p /data/local/tmp/gesang-shots && run-as dev.gesang.app cat files/$name.png > /data/local/tmp/gesang-shots/$name.png'"
            )
        ParcelFileDescriptor.AutoCloseInputStream(pfd).use { it.readBytes() }
    }

    private fun fixture(): AppState {
        val ownerId = "c87f69aa-65f9-4ecd-a077-786bfc621b39"
        val agentId = "ad5a7216-88e6-4169-852e-0681c5b05e24"
        val grant =
            GrantView(
                "ffba70b2-0a67-4155-bd69-71c2a5907bba",
                agentId,
                1,
                Permission.FULL_ACCESS,
                emptyList(),
                null,
            )
        val now = System.currentTimeMillis()
        val macId = "11111111-1111-4111-8111-111111111111"
        val linuxId = "22222222-2222-4222-8222-222222222222"
        val offlineId = "33333333-3333-4333-8333-333333333333"

        val nodes =
            listOf(
                NodeView(
                    nodeId = macId,
                    ownerId = ownerId,
                    name = "mac-primary",
                    os = NodeOsView.MACOS,
                    status = NodeStatusView.ONLINE,
                    tags = listOf("mac", "orca"),
                    capabilities = listOf("orca_chat", "orca_terminal"),
                    version = "0.1.0",
                    lastSeenAtMs = now,
                    createdAtMs = now - 3_600_000L,
                    activeSessionCount = 2uL,
                ),
                NodeView(
                    nodeId = linuxId,
                    ownerId = ownerId,
                    name = "linux-dev-01",
                    os = NodeOsView.LINUX,
                    status = NodeStatusView.ONLINE,
                    tags = listOf("linux", "claude"),
                    capabilities = listOf("claude_hooks"),
                    version = "0.1.0",
                    lastSeenAtMs = now,
                    createdAtMs = now - 7_200_000L,
                    activeSessionCount = 1uL,
                ),
                NodeView(
                    nodeId = offlineId,
                    ownerId = ownerId,
                    name = "linux-archive",
                    os = NodeOsView.LINUX,
                    status = NodeStatusView.OFFLINE,
                    tags = listOf("linux"),
                    capabilities = listOf("claude_hooks"),
                    version = "0.1.0",
                    lastSeenAtMs = now - 86_400_000L,
                    createdAtMs = now - 172_800_000L,
                    activeSessionCount = 0uL,
                ),
            )

        val remoteSessions =
            listOf(
                RemoteSessionView(
                    sessionId = "orca:chat-1",
                    nodeId = macId,
                    nodeName = "mac-primary",
                    adapter = SessionAdapterView.ORCA_CHAT,
                    title = "Review SSE graceful shutdown",
                    workspace = "gesang",
                    branch = "main",
                    status = RemoteSessionStatusView.WORKING,
                    lastMessagePreview = "Running clippy",
                    pendingDecisionCount = 0uL,
                    updatedAtMs = now - 120_000L,
                ),
                RemoteSessionView(
                    sessionId = "claude:run-7",
                    nodeId = linuxId,
                    nodeName = "linux-dev-01",
                    adapter = SessionAdapterView.CLAUDE_LINUX,
                    title = "Fix multi-host store test",
                    workspace = "gesang",
                    branch = "feat/hub",
                    status = RemoteSessionStatusView.NEEDS_DECISION,
                    lastMessagePreview = "Awaiting Bash approval",
                    pendingDecisionCount = 1uL,
                    updatedAtMs = now - 60_000L,
                ),
            )

        val decisions =
            listOf(
                DecisionCardView(
                    decisionId = "aaaa1111-1111-4111-8111-111111111111",
                    ownerId = ownerId,
                    nodeId = linuxId,
                    nodeName = "linux-dev-01",
                    sessionId = "claude:run-7",
                    kind = DecisionKindView.TOOL_PERMISSION,
                    status = DecisionStatusView.PENDING,
                    title = "Run shell command",
                    summary = "Execute workspace verification suite in gesang.",
                    detailJson = """{"toolName":"Bash","command":"cargo test -p gesang-host"}""",
                    commandPreview = "cargo test -p gesang-host",
                    options =
                        listOf(
                            DecisionOptionView("allow", "Allow once", DecisionOptionStyleView.PRIMARY),
                            DecisionOptionView("allow_session", "Allow for session", DecisionOptionStyleView.SECONDARY),
                            DecisionOptionView("deny", "Deny", DecisionOptionStyleView.DESTRUCTIVE),
                        ),
                    recommendedOptionId = "allow",
                    allowFreeText = false,
                    expiresAtMs = null,
                    createdAtMs = now - 60_000L,
                    resolvedAtMs = null,
                    resolution = null,
                ),
                DecisionCardView(
                    decisionId = "bbbb2222-2222-4222-8222-222222222222",
                    ownerId = ownerId,
                    nodeId = macId,
                    nodeName = "mac-primary",
                    sessionId = "orca:chat-1",
                    kind = DecisionKindView.CHOICE,
                    status = DecisionStatusView.PENDING,
                    title = "Select release branch",
                    summary = "Which branch should receive the documentation update?",
                    detailJson = "{}",
                    commandPreview = null,
                    options =
                        listOf(
                            DecisionOptionView("main", "main", DecisionOptionStyleView.PRIMARY),
                            DecisionOptionView("release", "release/v1", DecisionOptionStyleView.SECONDARY),
                        ),
                    recommendedOptionId = "main",
                    allowFreeText = true,
                    expiresAtMs = null,
                    createdAtMs = now - 180_000L,
                    resolvedAtMs = null,
                    resolution = null,
                ),
                DecisionCardView(
                    decisionId = "cccc3333-3333-4333-8333-333333333333",
                    ownerId = ownerId,
                    nodeId = macId,
                    nodeName = "mac-primary",
                    sessionId = "orca:chat-1",
                    kind = DecisionKindView.APPROVAL_FREEZE,
                    status = DecisionStatusView.PENDING,
                    title = "Approve production freeze",
                    summary = "Human-only confirmation required before proceeding.",
                    detailJson = "{}",
                    commandPreview = null,
                    options = emptyList(),
                    recommendedOptionId = null,
                    allowFreeText = false,
                    expiresAtMs = null,
                    createdAtMs = now - 300_000L,
                    resolvedAtMs = null,
                    resolution = null,
                ),
            )

        val memories =
            listOf(
                MemoryRecordView(
                    memoryId = "dddd1111-1111-4111-8111-111111111111",
                    category = MemoryCategoryView.RULE,
                    scope = "global",
                    title = "Always sign commits with DCO",
                    body = "Pass -s on every git commit for DCO sign-off.",
                    status = MemoryStatusView.APPROVED,
                    revision = 2,
                    supersedesMemoryId = null,
                    createdAtMs = now - 86_400_000L,
                    approvedAtMs = now - 82_000_000L,
                    validAtMs = now - 82_000_000L,
                ),
                MemoryRecordView(
                    memoryId = "dddd2222-2222-4222-8222-222222222222",
                    category = MemoryCategoryView.PITFALL,
                    scope = "storage",
                    title = "Enable SQLite foreign_keys per connection",
                    body = "SQLite disables foreign key enforcement unless PRAGMA foreign_keys = ON.",
                    status = MemoryStatusView.APPROVED,
                    revision = 1,
                    supersedesMemoryId = null,
                    createdAtMs = now - 43_200_000L,
                    approvedAtMs = now - 40_000_000L,
                    validAtMs = now - 40_000_000L,
                ),
            )

        val ideaDocId = "eeee1111-1111-4111-8111-111111111111"
        val specDocId = "eeee2222-2222-4222-8222-222222222222"
        val lineageDocs =
            listOf(
                LineageDocView(
                    docId = ideaDocId,
                    parentDocId = null,
                    parentPinnedRevision = null,
                    kind = LineageDocKindView.IDEA,
                    slug = "hub-v2-idea",
                    title = "Multi-Host Control Hub",
                    bodyMarkdown = "# Idea\nUnify macOS and Linux hosts with one mobile console.",
                    status = LineageDocStatusView.DRAFT,
                    revision = 2,
                    contentSha256 = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
                    drifted = false,
                    driftReasons = emptyList(),
                    updatedAtMs = now - 120_000L,
                    frozenAtMs = null,
                ),
                LineageDocView(
                    docId = specDocId,
                    parentDocId = ideaDocId,
                    parentPinnedRevision = 1,
                    kind = LineageDocKindView.SPEC,
                    slug = "hub-v2-spec",
                    title = "Control Plane Wire Spec",
                    bodyMarkdown = "# Spec\nExact REST, SSE, and WebSocket contracts.",
                    status = LineageDocStatusView.FROZEN,
                    revision = 1,
                    contentSha256 = "1234567890abcdef1234567890abcdef1234567890abcdef1234567890abcdef",
                    drifted = true,
                    driftReasons =
                        listOf(
                            "ancestor 'hub-v2-idea' (idea) is draft instead of frozen",
                            "'hub-v2-spec' pins parent 'hub-v2-idea' at r1, but current revision is r2",
                        ),
                    updatedAtMs = now - 600_000L,
                    frozenAtMs = now - 540_000L,
                ),
            )

        return AppState(
            endpoint = "https://gesang.example",
            session = SessionView(ownerId, agentId, grant, null, now),
            connection = Connection.ONLINE,
            nodes = nodes,
            remoteSessions = remoteSessions,
            decisions = decisions,
            memories = memories,
            lineageDocs = lineageDocs,
            hubObservation = ObservationConnection.LIVE,
            observation = ObservationConnection.LIVE,
        )
    }
}
