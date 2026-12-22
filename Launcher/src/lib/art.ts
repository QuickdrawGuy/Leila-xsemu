const files = import.meta.glob<string>("../assets/local/*.{png,webp}", {
  eager: true, query: "?url", import: "default",
});
const slot = (name: string): string | undefined => files["../assets/local/" + name];

export const art = {
  cover: slot("cover.webp"),
  hero: slot("hero.png"),
  background: {
    dark: slot("background-dark.webp"),
    winter: slot("background-winter.webp"),
    contrast: undefined,
  },
  icon: {
    play: slot("icon-play.png"),
    library: slot("icon-library.png"),
    settings: slot("icon-settings.png"),
    controls: slot("icon-controls.png"),
    fixes: slot("icon-fixes.png"),
    help: slot("icon-help.png"),
  },
};
