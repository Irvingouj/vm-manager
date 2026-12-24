export const targets = ["linux-x64", "darwin-arm64", "win32-x64"];

export function nativeName(target) {
  return `@vibe-local/tool-${target}`;
}

export function host() {
  const { platform, arch } = process;
  const target = `${platform}-${arch}`;
  if (!targets.includes(target)) throw new Error(`unsupported host ${target}`);
  if (platform === "linux" && !process.report.getReport().header.glibcVersionRuntime) {
    throw new Error(`unsupported host ${target}: glibc required`);
  }
  return {
    name: nativeName(target),
    program: platform === "win32" ? "vibe.exe" : "vibe",
    constraints: {
      os: [platform],
      cpu: [arch],
      ...(platform === "linux" && { libc: ["glibc"] }),
    },
  };
}
