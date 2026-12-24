// The Application's own database, as a Drizzle schema: the notes its Users
// write on open incidents of the shared `devops` database.
import { integer, pgTable, serial, text } from "drizzle-orm/pg-core";

export const notes = pgTable("notes", {
  id: serial("id").primaryKey(),
  incidentId: integer("incident_id").notNull(),
  body: text("body").notNull(),
});
