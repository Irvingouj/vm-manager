import { relations } from "drizzle-orm";
import { costs, services, teams } from "./schema.ts";

export const teamsRelations = relations(teams, ({ many }) => ({
  services: many(services),
  costs: many(costs),
}));

export const costsRelations = relations(costs, ({ one }) => ({
  team: one(teams, { fields: [costs.teamId], references: [teams.id] }),
}));

export const servicesRelations = relations(services, ({ one }) => ({
  team: one(teams, { fields: [services.teamId], references: [teams.id] }),
}));
