package de.tbuck.satchel.background

import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import android.os.Bundle
import androidx.core.app.RemoteInput
import androidx.work.ListenableWorker.Result
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [31])
class NotificationReplyTest {
  private val context: Context = RuntimeEnvironment.getApplication()
  private val manager = context.getSystemService(NotificationManager::class.java)

  private fun post(reply: String, target: String?) {
    shadowOf(RuntimeEnvironment.getApplication())
      .grantPermissions(android.Manifest.permission.POST_NOTIFICATIONS)
    assertNull(SatchelNotifications.showMail(
      context, "message", "thread", "account", "Work", "Ann", "Lunch", "Hi", false, reply, target,
    ))
  }

  private fun banner() = manager.activeNotifications.single { it.tag == "message" }.notification

  private fun replyActions() = banner().actions.filter { it.title == "Reply" }

  @Test fun onlyADirectChatReplyHasATextField() {
    post("chat", "ann@x.test")
    assertEquals(SatchelNotifications.KEY_REPLY_TEXT, replyActions().single().remoteInputs.single().resultKey)
    manager.cancelAll()
    post("chat_composer", null)
    assertNull(replyActions().single().remoteInputs)
    manager.cancelAll()
    post("chat", null)
    assertNull(replyActions().single().remoteInputs)
  }

  /** Mail is answered after a tap opens it; its third action is Delete. */
  @Test fun mailOffersDeleteInsteadOfReply() {
    for (mode in listOf("direct", "composer", "none")) {
      post(mode, "ann@x.test")
      assertTrue(replyActions().isEmpty())
      assertEquals("Delete", banner().actions.last().title)
      manager.cancelAll()
    }
  }

  @Test fun theTypedTextIsKeptBeforeAnythingElseRuns() {
    post("chat", "ann@x.test")
    val action = replyActions().single()
    val intent = shadowOf(action.actionIntent).savedIntent
    RemoteInput.addResultsToIntent(
      arrayOf(RemoteInput.Builder(SatchelNotifications.KEY_REPLY_TEXT).build()),
      intent,
      Bundle().apply { putCharSequence(SatchelNotifications.KEY_REPLY_TEXT, "  on my way \n") },
    )
    val scheduled = mutableListOf<String>()
    NotificationReplyIntake.accept(context, Intent(intent)) { _, id -> scheduled.add(id) }

    val pending = PendingReplies.load(context, scheduled.single())!!
    assertEquals("on my way", pending.text)
    assertEquals(listOf("message", "thread", "account", "ann@x.test"),
      listOf(pending.messageId, pending.threadId, pending.accountId, pending.target))
    // The banner shows the text and offers no second submit.
    assertNull(banner().actions)
    assertEquals(listOf("message"), SatchelNotifications.activeMailEventIds(context))
  }

  private fun pending(): PendingReply {
    val reply = PendingReply("r-1", "message", "thread", "account", "ann@x.test", "typed")
    assertTrue(PendingReplies.save(context, reply))
    return reply
  }

  private val ops = mutableListOf<String>()

  /** Rust's side: `queued` for the first half, then `status`. */
  private fun native(status: String?, undoSeconds: Int = 0, onDeliver: () -> Unit = {}): ReplyNative =
    { _, _, raw ->
      val request = JSONObject(raw)
      val op = request.getString("op")
      ops.add(op)
      when (op) {
        "queue" -> {
          assertEquals("typed", request.getString("text"))
          assertEquals("Reply", request.getString("emptySubject"))
          """{"status":"queued","undoSeconds":$undoSeconds}"""
        }
        "deliver" -> {
          onDeliver()
          status?.let { """{"status":"$it"}""" }
        }
        "undo" -> """{"status":"${status}"}"""
        else -> """{"status":"acknowledged"}"""
      }
    }

  private fun run(status: String?, attempt: Int = 0): Result =
    runNotificationReply(context, "r-1", attempt, native(status))

  private fun titles() = manager.activeNotifications
    .mapNotNull { it.notification.extras.getCharSequence("android.title")?.toString() }

  @Test fun aSentReplyClearsTheBannerTheFileAndThenTheClaim() {
    post("direct", "ann@x.test")
    pending()
    assertEquals(Result.success(), run("sent"))
    assertTrue(PendingReplies.ids(context).isEmpty())
    assertTrue(manager.activeNotifications.isEmpty())
    assertEquals(listOf("queue", "deliver", "ack"), ops)
  }

  @Test fun theBannerOffersUndoWhileTheSendWaits() {
    post("direct", "ann@x.test")
    pending()
    var offered = emptyList<String>()
    val deliver = native("undone", 10) { offered = banner().actions.map { it.title.toString() } }
    assertEquals(Result.success(), runNotificationReply(context, "r-1", 0, deliver))
    assertEquals(listOf("Undo"), offered)
    assertEquals(listOf("Reply saved as draft"), titles())
  }

  @Test fun undoSaysWhereTheTextWent() {
    post("direct", "ann@x.test")
    pending()
    runNotificationReplyUndo(context, "r-1", native("too_late"))
    assertEquals(listOf("Ann"), titles())
    runNotificationReplyUndo(context, "r-1", native("undone"))
    assertEquals(listOf("Reply saved as draft"), titles())
    // The reply worker still owns the file.
    assertEquals(listOf("r-1"), PendingReplies.ids(context))
  }

  @Test fun aDraftOrAnOutboxItemIsSaidOnScreen() {
    pending()
    run("draft")
    assertEquals(listOf("Reply saved as draft"), titles())
    assertTrue(PendingReplies.ids(context).isEmpty())
    manager.cancelAll()
    pending()
    assertEquals(Result.retry(), run("pending"))
    assertEquals(listOf("r-1"), PendingReplies.ids(context))
    assertEquals(Result.success(), run("pending", 5))
    assertEquals(listOf("Reply not sent"), titles())
    assertTrue(PendingReplies.ids(context).isEmpty())
  }

  @Test fun anUnstoredReplyKeepsItsTextButNotOnScreen() {
    pending()
    assertEquals(Result.retry(), run("not_stored"))
    assertEquals(Result.retry(), run(null))
    assertEquals(Result.success(), run(null, 5))
    assertEquals(listOf("r-1"), PendingReplies.ids(context))
    val shown = manager.activeNotifications.single().notification
    val text = shown.extras.getCharSequence("android.text").toString()
    assertFalse(text.contains("typed"))
    assertFalse(shown.extras.getCharSequence("android.bigText").toString().contains("typed"))
    assertFalse(ops.contains("ack"))
  }

  @Test
  @Config(sdk = [26, 30])
  fun belowAndroid12ReplyOpensTheAppAndNoWorkerRuns() {
    for (mode in listOf("chat", "chat_encrypted", "chat_composer")) {
      post(mode, "ann@x.test")
      val action = replyActions().single()
      assertNull(action.remoteInputs)
      assertTrue(shadowOf(action.actionIntent).isActivityIntent)
      assertCarriesTheTarget(shadowOf(action.actionIntent).savedIntent, true)
      manager.cancelAll()
    }
    assertFalse(NotificationReplyScheduler.enqueue(context, "r-1"))
    assertFalse(NotificationReplyScheduler.undo(context, "r-1"))
    val scheduled = mutableListOf<String>()
    NotificationReplyIntake.accept(context, Intent()) { _, id -> scheduled.add(id) }
    assertTrue(scheduled.isEmpty())
  }

  @Test
  @Config(sdk = [31, 34])
  fun fromAndroid12ReplyAsksForTheUnlock() {
    for (mode in listOf("chat", "chat_encrypted")) {
      post(mode, "ann@x.test")
      val action = replyActions().single()
      assertNotNull(action.remoteInputs)
      assertTrue(action.isAuthenticationRequired)
      val intent = shadowOf(action.actionIntent).savedIntent
      assertTrue(intent.getBooleanExtra(SatchelNotifications.EXTRA_REPLY_CHAT, false))
      assertEquals(
        mode == "chat_encrypted",
        intent.getBooleanExtra(SatchelNotifications.EXTRA_REPLY_ENCRYPTED, false),
      )
      manager.cancelAll()
    }
  }

  @Test fun aChatThatCannotBeAnsweredInlineOpensTheChat() {
    post("chat_composer", "ann@x.test")
    val action = replyActions().single()
    assertNull(action.remoteInputs)
    assertCarriesTheTarget(shadowOf(action.actionIntent).savedIntent, true)
  }

  /** The tap survives a cold start with its message and whether it is a chat. */
  private fun assertCarriesTheTarget(intent: Intent, chat: Boolean) {
    PendingNavigation.capture(context, intent)
    val expected = PendingNavigation.PendingNotification("thread", "satchel.reply", "message", chat)
    assertEquals(expected, PendingNavigation.consume(context))
    assertNull(PendingNavigation.consume(context).threadId)
  }

  @Test fun anUnreadableReplyIsNeitherAcknowledgedNorRemoved() {
    pending()
    val file = context.filesDir.resolve("notification-replies/r-1.json")
    file.writeText("{")
    assertEquals(Result.retry(), run("sent"))
    assertEquals(Result.success(), run("sent", 5))
    assertTrue(file.exists())
    assertTrue(ops.isEmpty())
  }

  @Test fun aReplyAlreadyRemovedIsStillAcknowledged() {
    assertEquals(Result.success(), run("sent"))
    assertEquals(listOf("ack"), ops)
  }

  @Test fun anUnknownDeliveryAsksToCheckSentFirst() {
    pending()
    run("delivery_unknown")
    assertEquals(listOf("Check Sent before retrying"), titles())
    assertTrue(PendingReplies.ids(context).isEmpty())
  }
}
