/** Use the keyboard attached to the desktop, independently of the execution host. */
export function shortcutLabel(
  text: string,
  platform = navigator.platform,
): string {
  if (!/^Win/i.test(platform)) return text;
  return text
    .replaceAll("⌘", "Ctrl")
    .replaceAll("Command", "Ctrl")
    .replaceAll("⌥", "Alt")
    .replaceAll("Option", "Alt");
}
