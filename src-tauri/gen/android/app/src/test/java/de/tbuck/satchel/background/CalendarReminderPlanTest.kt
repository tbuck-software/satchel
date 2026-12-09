package de.tbuck.satchel.background

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class CalendarReminderPlanTest {
  private fun reminder(id: String, at: Long) = CalendarReminder(id, at, id, "", id, "")

  private val now = 10 * CalendarReminderPlan.STALE_MS

  private fun ids(reminders: List<CalendarReminder>) = reminders.map { it.id }

  @Test
  fun aLateAlarmStaysOnlyWhileItsFiringStillExists() {
    val held = listOf(
      reminder("kept", now + 10),
      reminder("gone", now + 20),
      reminder("late", now - 1),
      reminder("deleted", now - 2),
    )
    val wanted = listOf(reminder("kept", now + 10), reminder("new", now + 40))

    val change = CalendarReminderPlan.replace(held, wanted, setOf("late"), now)

    assertEquals(listOf("gone", "deleted"), ids(change.cancel))
    assertEquals(listOf("kept", "new"), ids(change.schedule))
    assertEquals(listOf("kept", "new", "late"), ids(change.stored))
  }

  @Test
  fun aTimeThatPassedUnheldIsNotAccepted() {
    val wanted = listOf(reminder("missed", now - 1), reminder("due", now - 2))

    val change = CalendarReminderPlan.replace(listOf(reminder("due", now - 2)), wanted, emptySet(), now)

    assertEquals(listOf("due"), ids(change.stored))
  }

  @Test
  fun anAlarmShowsOnlyWhatTheCurrentPlanHoldsForThatMoment() {
    val held = listOf(reminder("a", now))

    assertEquals("a", CalendarReminderPlan.current(held, "a", now)?.id)
    assertNull(CalendarReminderPlan.current(held, "a", now - 60_000))
    assertNull(CalendarReminderPlan.current(held, "deleted", now))
  }

  @Test
  fun staleRemindersAreForgotten() {
    val held = listOf(reminder("old", now - CalendarReminderPlan.STALE_MS))
    val change = CalendarReminderPlan.replace(held, emptyList(), setOf("old"), now)
    assertEquals(emptyList<CalendarReminder>(), change.stored)
    assertEquals(listOf("old"), ids(change.cancel))
  }

  @Test
  fun aRefusalIsReportedUntilItIsOldAndOnceWhenRepeated() {
    val first = CalendarReminderPlan.refuse(emptyList(), "a", now)
    val again = CalendarReminderPlan.refuse(first, "a", now + 5)

    assertEquals(listOf(CalendarReminderPlan.Refusal("a", now + 5)), again)
    assertEquals(
      listOf("a"),
      CalendarReminderPlan.recent(again, now + CalendarReminderPlan.STALE_MS - 1).map { it.id },
    )
    assertEquals(
      emptyList<CalendarReminderPlan.Refusal>(),
      CalendarReminderPlan.recent(again, now + 5 + CalendarReminderPlan.STALE_MS),
    )
  }

  @Test
  fun aNewRefusalDropsOnesTooOldToMatter() {
    val old = listOf(CalendarReminderPlan.Refusal("old", now - CalendarReminderPlan.STALE_MS))

    val list = CalendarReminderPlan.refuse(old, "new", now)

    assertEquals(listOf("new"), list.map { it.id })
  }
}
