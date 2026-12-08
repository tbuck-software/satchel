package de.tbuck.satchel.background

import org.junit.Assert.assertEquals
import org.junit.Test

class CalendarReminderPlanTest {
  private fun reminder(id: String, at: Long) = CalendarReminder(id, at, id, "", id, "")

  private val now = 10 * CalendarReminderPlan.STALE_MS

  @Test
  fun replacingCancelsOnlyFutureAlarmsThatAreNoLongerWanted() {
    val held = listOf(reminder("kept", now + 10), reminder("gone", now + 20), reminder("late", now - 1))
    val wanted = listOf(reminder("kept", now + 30), reminder("new", now + 40))

    assertEquals(listOf("gone"), CalendarReminderPlan.cancelled(held, wanted, now).map { it.id })
    assertEquals(listOf("kept", "new", "late"), CalendarReminderPlan.stored(held, wanted, now).map { it.id })
  }

  @Test
  fun staleRemindersAreForgotten() {
    val held = listOf(reminder("old", now - CalendarReminderPlan.STALE_MS))
    assertEquals(emptyList<CalendarReminder>(), CalendarReminderPlan.stored(held, emptyList(), now))
  }
}
