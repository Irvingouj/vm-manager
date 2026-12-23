const greeting = document.querySelector("#greeting")!;
const lazy = document.querySelector("#module")!;
const statusLine = document.querySelector("#worker")!;

async function greet() {
  const response = await fetch("/api/hello");
  if (!response.ok) throw new Error(response.statusText);
  const user = await response.json();
  greeting.textContent = `Hello, ${user.id}!`;
}

void greet().catch(() => {
  greeting.textContent = "Could not load your profile.";
});

void import("./message").then(
  ({ message }) => {
    lazy.textContent = message;
    lazy.classList.add("ready");
  },
  () => { lazy.textContent = "Module failed to load"; },
);

const worker = new Worker(new URL("./worker.ts", import.meta.url), { type: "module" });
worker.onmessage = (event: MessageEvent<string>) => {
  statusLine.textContent = event.data;
  statusLine.classList.add("ready");
  worker.terminate();
};
worker.onerror = () => {
  statusLine.textContent = "Worker failed to start";
  worker.terminate();
};
worker.postMessage("ping");
