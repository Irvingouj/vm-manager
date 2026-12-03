// What a browser has and the platform does not serve is not in a project's
// types; what the platform serves is (CONTRACT.md, "A project is
// type-checked against what the platform serves").

// @expect TS2304 Cannot find name 'WebSocket'
export const opened = new WebSocket("wss://example.test/");

export const answer: Promise<Response> = fetch("https://example.test/");
