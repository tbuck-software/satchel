package de.tbuck.satchel.share

import android.content.ClipData
import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.database.MatrixCursor
import android.net.Uri
import android.provider.OpenableColumns
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.io.ByteArrayInputStream
import java.io.File
import java.io.InputStream

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class ShareTargetTest {
  private val context: Context = RuntimeEnvironment.getApplication()
  private val own = "${context.packageName}.fileprovider"

  private fun send(configure: Intent.() -> Unit) = Intent(Intent.ACTION_SEND).apply(configure)

  private fun register(uri: Uri, stream: InputStream) {
    shadowOf(context.contentResolver).registerInputStream(uri, stream)
  }

  private fun bytes(count: Int) = ByteArrayInputStream(ByteArray(count) { 1 })

  @Test fun sharedLinkWithSubjectBecomesTextAndSubject() {
    val parsed = ShareIntent.parse(
      send {
        type = "text/plain"
        putExtra(Intent.EXTRA_TEXT, "https://example.org/a")
        putExtra(Intent.EXTRA_SUBJECT, " Page\ntitle ")
      },
      own,
    )!!
    assertEquals("https://example.org/a", parsed.text)
    assertEquals("Page title", parsed.subject)
    assertTrue(parsed.uris.isEmpty())
  }

  @Test fun intentsThatShareNothingAreIgnored() {
    assertNull(ShareIntent.parse(send { type = "text/plain" }, own))
    assertNull(ShareIntent.parse(Intent(Intent.ACTION_VIEW), own))
    assertNull(ShareIntent.parse(null, own))
  }

  @Test fun fileUrisAndOwnProviderAreRefusedNotOpened() {
    val parsed = ShareIntent.parse(
      Intent(Intent.ACTION_SEND_MULTIPLE).apply {
        type = "*/*"
        putParcelableArrayListExtra(
          Intent.EXTRA_STREAM,
          arrayListOf(
            Uri.parse("file:///data/data/de.tbuck.satchel/databases/satchel.db"),
            Uri.parse("content://$own/satchel_cache/secret"),
            Uri.parse("content://media/external/images/1"),
          ),
        )
      },
      own,
    )!!
    assertEquals(listOf("content://media/external/images/1"), parsed.uris.map { it.toString() })
    assertEquals(2, parsed.refused.size)
  }

  @Test fun userQualifiedOwnAuthoritiesAreRefused() {
    val parsed = ShareIntent.parse(
      Intent(Intent.ACTION_SEND_MULTIPLE).apply {
        putParcelableArrayListExtra(
          Intent.EXTRA_STREAM,
          arrayListOf(
            Uri.parse("content://0@$own/satchel_cache/secret"),
            Uri.parse("content://10@${own.uppercase()}/satchel_cache/secret"),
            Uri.parse("content://media/external/images/1"),
          ),
        )
      },
      own,
    )!!
    assertEquals(listOf("content://media/external/images/1"), parsed.uris.map { it.toString() })
    assertEquals(2, parsed.refused.size)
    assertTrue(ShareIntent.isOwnAuthority("0@$own", own))
    assertTrue(ShareIntent.isOwnAuthority("10@$own", own))
    assertFalse(ShareIntent.isOwnAuthority("0@other.provider", own))
  }

  @Test fun textOnlySendMultipleJoinsItemsInOrderUnderOneLimit() {
    val parsed = ShareIntent.parse(
      Intent(Intent.ACTION_SEND_MULTIPLE).apply {
        type = "text/plain"
        putCharSequenceArrayListExtra(Intent.EXTRA_TEXT, arrayListOf("first", "https://example.org/b", "third"))
      },
      own,
    )!!
    assertEquals("first\nhttps://example.org/b\nthird", parsed.text)
    val long = ShareIntent.parse(
      Intent(Intent.ACTION_SEND_MULTIPLE).apply {
        putCharSequenceArrayListExtra(Intent.EXTRA_TEXT, arrayListOf("a".repeat(150_000), "b".repeat(150_000)))
      },
      own,
    )!!
    assertEquals(ShareLimits.MAX_TEXT_CHARS, long.text!!.length)
  }

  @Test fun clipDataTextIsReadWhenThereIsNoExtraText() {
    val parsed = ShareIntent.parse(send { clipData = ClipData.newPlainText("x", "from clip") }, own)!!
    assertEquals("from clip", parsed.text)
  }

  @Test fun streamsBeyondTheCapAreCountedNotSilentlyDropped() {
    val uris = ArrayList((0 until ShareLimits.MAX_URIS + 3).map { Uri.parse("content://media/external/images/$it") })
    val parsed = ShareIntent.parse(
      Intent(Intent.ACTION_SEND_MULTIPLE).apply { putParcelableArrayListExtra(Intent.EXTRA_STREAM, uris) },
      own,
    )!!
    assertEquals(ShareLimits.MAX_URIS, parsed.uris.size)
    assertEquals(3, parsed.omitted)
  }

  @Test fun clipDataIsTheFallbackForStreams() {
    val uri = Uri.parse("content://media/external/images/7")
    val parsed = ShareIntent.parse(send { clipData = ClipData.newRawUri("x", uri) }, own)!!
    assertEquals(listOf(uri), parsed.uris)
  }

  @Test fun recipientsComeFromTheShareExtras() {
    val parsed = ShareIntent.parse(
      send {
        putExtra(Intent.EXTRA_TEXT, "hi")
        putExtra(Intent.EXTRA_EMAIL, arrayOf("a@example.org", "not an address", " b@example.org "))
      },
      own,
    )!!
    assertEquals(listOf("a@example.org", "b@example.org"), parsed.to)
  }

  @Test fun clearingStopsAShareFromBeingStagedTwice() {
    val intent = send { putExtra(Intent.EXTRA_TEXT, "x") }
    ShareIntent.clear(intent)
    assertFalse(ShareIntent.isShare(intent))
    assertNull(ShareIntent.parse(intent, own))
  }

  @Test fun fileNamesCannotCarryAPath() {
    val uri = Uri.parse("content://p/1")
    assertEquals("passwd", ShareIntent.fileName("../../etc/passwd", uri))
    assertEquals("hidden", ShareIntent.fileName("..hidden", uri))
    assertEquals("attachment", ShareIntent.fileName("  ", Uri.parse("content://p/")))
    assertEquals("photo.jpg", ShareIntent.fileName("photo", uri, "image/jpeg"))
    assertTrue(ShareIntent.fileName("a".repeat(500) + ".pdf", uri).length <= ShareLimits.MAX_NAME_CHARS)
    assertTrue(ShareIntent.fileName("a".repeat(500) + ".pdf", uri).endsWith(".pdf"))
  }

  @Test fun mimeTypePrefersTheProviderAndNeverKeepsAWildcard() {
    assertEquals("image/png", ShareIntent.mimeType("image/png", "image/*", "x.jpg"))
    assertEquals("image/jpeg", ShareIntent.mimeType(null, "image/jpeg", "x.png"))
    assertEquals("application/pdf", ShareIntent.mimeType(null, "*/*", "x.pdf"))
    assertEquals("application/octet-stream", ShareIntent.mimeType(null, "*/*", "x.unknownext"))
    assertEquals("application/octet-stream", ShareIntent.mimeType("bad type", null, "noext"))
  }

  @Test fun stagesFilesWithinTheComposerLimits() {
    val a = Uri.parse("content://share.test/a")
    val b = Uri.parse("content://share.test/b")
    val c = Uri.parse("content://share.test/c")
    val d = Uri.parse("content://share.test/d")
    register(a, bytes(10_000_000))
    register(b, bytes(9_000_000))
    register(c, bytes(2_000_000)) // 21 MB in total: over the composer's budget
    register(d, bytes(25_000_001)) // longer than what is left of the budget
    val staged = ShareInbox.stage(
      context,
      ParsedShare(null, null, emptyList(), emptyList(), emptyList(), listOf(a, b, c, d), emptyList(), intentType = "*/*"),
    )
    assertEquals(2, staged.files.size)
    assertEquals(19_000_000L, staged.files.sumOf { it.size })
    assertEquals(listOf("totalExceeded", "totalExceeded"), staged.rejected.map { it.reason })
    assertEquals(19_000_000L, staged.rejected.first().usedBytes)
    staged.files.forEach {
      assertTrue(File(it.path).canonicalPath.startsWith(File(context.cacheDir, ShareInbox.DIRECTORY).canonicalPath))
      assertEquals(it.size, File(it.path).length())
    }
    // Rejected copies leave nothing behind: two files and the metadata.
    assertEquals(3, File(staged.files.first().path).parentFile!!.listFiles()!!.size)
  }

  /** Declares a size without a stream, like a provider that knows a file is huge. */
  class SizedProvider : ContentProvider() {
    override fun onCreate() = true
    override fun query(uri: Uri, p: Array<String>?, s: String?, a: Array<String>?, o: String?) =
      MatrixCursor(arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)).apply {
        addRow(arrayOf("movie.mp4", 30_000_000L))
      }
    override fun getType(uri: Uri) = "video/mp4"
    override fun insert(uri: Uri, values: ContentValues?): Uri? = null
    override fun delete(uri: Uri, s: String?, a: Array<String>?) = 0
    override fun update(uri: Uri, v: ContentValues?, s: String?, a: Array<String>?) = 0
  }

  @Test fun aDeclaredSizeOverTheFileLimitIsRejectedWithoutReading() {
    Robolectric.buildContentProvider(SizedProvider::class.java).create("sized.test")
    val staged = ShareInbox.stage(
      context,
      ParsedShare(null, null, emptyList(), emptyList(), emptyList(), listOf(Uri.parse("content://sized.test/1")), emptyList(), intentType = null),
    )
    assertTrue(staged.files.isEmpty())
    assertEquals(listOf("tooLarge"), staged.rejected.map { it.reason })
    assertEquals("movie.mp4", staged.rejected.single().name)
  }

  @Test fun anUnreadableStreamIsReportedNotThrown() {
    val staged = ShareInbox.stage(
      context,
      ParsedShare("s", "t", emptyList(), emptyList(), emptyList(), listOf(Uri.parse("content://share.test/missing")), emptyList(), intentType = null),
    )
    assertTrue(staged.files.isEmpty())
    assertEquals(listOf("readFailed"), staged.rejected.map { it.reason })
    assertEquals("t", staged.text)
  }

  @Test fun aStagedShareSurvivesProcessDeathUntilItIsAcknowledged() {
    val a = Uri.parse("content://share.test/persist")
    register(a, bytes(1234))
    val staged = ShareInbox.stage(
      context,
      ParsedShare("subject", "text", listOf("a@example.org"), emptyList(), emptyList(), listOf(a), emptyList(), omitted = 2, intentType = "*/*"),
    )
    val directory = File(staged.files.single().path).parentFile!!
    assertTrue(File(directory, "share.json").isFile)

    val restored = stagedShareFromJson(JSONObject(File(directory, "share.json").readText()), directory)!!
    assertEquals(staged.token, restored.token)
    assertEquals("subject", restored.subject)
    assertEquals(listOf("a@example.org"), restored.to)
    assertEquals(2, restored.omitted)
    assertEquals(1234L, restored.files.single().size)
    assertEquals(staged.files.single().name, restored.files.single().name)

    ShareInbox.acknowledge(context, staged.token)
    assertFalse(directory.exists())
  }

  @Test fun textOnlySharesArePersistedToo() {
    val staged = ShareInbox.stage(
      context,
      ParsedShare(null, "just text", emptyList(), emptyList(), emptyList(), emptyList(), emptyList(), intentType = "text/plain"),
    )
    val directory = File(File(context.cacheDir, ShareInbox.DIRECTORY), staged.token)
    assertEquals("just text", stagedShareFromJson(JSONObject(File(directory, "share.json").readText()), directory)!!.text)
    ShareInbox.acknowledge(context, staged.token)
  }

  @Test fun acknowledgeIgnoresTokensThatAreNotOurs() {
    val outside = File(context.cacheDir, "keep-me").apply { mkdirs() }
    ShareInbox.acknowledge(context, "../keep-me")
    assertTrue(outside.isDirectory)
  }

  private fun shareIntent(uri: Uri) = Intent(Intent.ACTION_SEND).apply {
    type = "*/*"
    putExtra(Intent.EXTRA_STREAM, uri)
  }

  @Test fun aShareTheWebviewHoldsSurvivesEvictionAndCanBeSkipped() {
    ShareInbox.resetForTest()
    fun capture(name: String) {
      val uri = Uri.parse("content://share.test/$name")
      register(uri, bytes(3))
      ShareInbox.capture(context, shareIntent(uri))
      ShareInbox.awaitIdle()
    }
    capture("held")
    val held = ShareInbox.peek()!!
    (1..5).forEach { capture("later$it") }

    assertTrue(File(held.files.single().path).isFile)
    assertEquals(held.token, ShareInbox.peek()!!.token)
    val next = ShareInbox.peek(listOf(held.token))!!
    assertEquals(1, next.droppedShares)

    val tokens = mutableListOf<String>()
    while (true) tokens.add((ShareInbox.peek(tokens) ?: break).token)
    assertEquals(5, tokens.size)
    tokens.forEach { ShareInbox.acknowledge(context, it) }
  }

  @Test fun aHeldShareSurvivesARestartHoweverOldItIsAndStaysProtectedFromTheCap() {
    ShareInbox.resetForTest()
    File(context.cacheDir, ShareInbox.DIRECTORY).deleteRecursively()
    fun intent(name: String): Intent {
      val uri = Uri.parse("content://share.test/$name")
      register(uri, bytes(3))
      return shareIntent(uri)
    }
    fun capture(name: String) {
      ShareInbox.capture(context, intent(name))
      ShareInbox.awaitIdle()
    }
    capture("held")
    val held = ShareInbox.peek()!!
    (1..4).forEach { capture("waiting$it") }
    val directory = File(File(context.cacheDir, ShareInbox.DIRECTORY), held.token)

    ShareInbox.resetForTest() // the process died with the share unacknowledged
    assertTrue(directory.setLastModified(System.currentTimeMillis() - 48L * 60 * 60 * 1000))
    // Launched by a sixth share: it is staged only after the others are back.
    ShareInbox.onLaunch(context, intent("sixth"), fresh = true)
    ShareInbox.awaitIdle()

    assertTrue(File(held.files.single().path).isFile)
    assertEquals(held.token, ShareInbox.peek()!!.token)
    assertEquals(1, ShareInbox.peek(listOf(held.token))!!.droppedShares)
    val tokens = mutableListOf<String>()
    while (true) tokens.add((ShareInbox.peek(tokens) ?: break).token)
    assertEquals(5, tokens.size)
    tokens.forEach { ShareInbox.acknowledge(context, it) }
  }

  @Test fun peekLeavesTheShareInPlaceAndOnlyAckRemovesIt() {
    ShareInbox.resetForTest()
    val uri = Uri.parse("content://share.test/peek")
    register(uri, bytes(100))
    ShareInbox.onLaunch(context, shareIntent(uri), fresh = true)
    ShareInbox.awaitIdle()

    val first = ShareInbox.peek()!!
    assertEquals(first.token, ShareInbox.peek()!!.token)
    val file = File(first.files.single().path)
    assertTrue(file.isFile)

    ShareInbox.acknowledge(context, first.token)
    assertNull(ShareInbox.peek())
    assertFalse(file.exists())
    // A second ack, and one for a token nobody knows, are no-ops.
    ShareInbox.acknowledge(context, first.token)
    ShareInbox.acknowledge(context, "00000000-0000-0000-0000-000000000000")
  }

  @Test fun onlyAStrictUuidNamesAFolder() {
    val decoy = File(File(context.cacheDir, ShareInbox.DIRECTORY), "not-a-uuid-but-36-chars-long-aaaaaaaaaa").apply { mkdirs() }
    ShareInbox.acknowledge(context, decoy.name)
    assertTrue(decoy.isDirectory)
    decoy.deleteRecursively()
  }

  @Test fun aNewProcessRestoresStagedSharesEvenWithASavedInstanceState() {
    val uri = Uri.parse("content://share.test/restore")
    register(uri, bytes(10))
    val staged = ShareInbox.stage(
      context,
      ParsedShare("s", "t", emptyList(), emptyList(), emptyList(), listOf(uri), emptyList(), intentType = "*/*"),
    )
    ShareInbox.resetForTest() // the process "died": nothing is queued, nothing restored yet

    // Recreated Activity: fresh = false, no intent to capture.
    ShareInbox.onLaunch(context, null, fresh = false)
    ShareInbox.awaitIdle()
    assertEquals(staged.token, ShareInbox.peek()!!.token)

    // Once per process: later launches do not queue it again after an ack.
    ShareInbox.acknowledge(context, staged.token)
    ShareInbox.onLaunch(context, null, fresh = false)
    ShareInbox.awaitIdle()
    assertNull(ShareInbox.peek())
  }

  @Test fun aRecreatedActivityDoesNotStageTheLaunchIntentAgain() {
    ShareInbox.resetForTest()
    val uri = Uri.parse("content://share.test/again")
    register(uri, bytes(10))
    ShareInbox.onLaunch(context, shareIntent(uri), fresh = false)
    ShareInbox.awaitIdle()
    assertNull(ShareInbox.peek())
  }
}

