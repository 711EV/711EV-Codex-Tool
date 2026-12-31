export const releaseNotes = new Map([
  ["1.2.8", ["优化用户体验"]],
  ["1.2.7", ["优化线路提升访问速度"]],
  ["1.2.6", ["移除会话清理功能", "按功能设置安全防护范围"]],
]);

export function updateNotes(version) {
  return releaseNotes.get(version)?.map((line, index) => `${index + 1}、${line}`).join("\n");
}
