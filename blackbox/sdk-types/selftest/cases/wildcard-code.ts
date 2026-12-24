// @selftest fail
// A wildcard cannot satisfy the requirement for an exact diagnostic code.
// @expect TS*
export const n: number = "not a number";
