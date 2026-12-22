export type FixText = { title: string; text: string; cost?: string };

export const FIX_GROUPS: { id: string; name: string; hint: string; fixes: Record<string, FixText> }[] = [
  {
    id: "picture",
    name: "Picture",
    hint: "Blur, black scenes, tearing and ghosting.",
    fixes: {
      LEILA_DOF: {
        title: "Blurry flickering",
        text: "May help if the whole picture goes blurry for a moment while you play.",
        cost: "Backgrounds stay sharp in close-up shots and cutscenes, and FPS may drop a little.",
      },
      LEILA_AMD_CUTSCENE_COMPUTE: {
        title: "Black cutscenes on Radeon RX 6000",
        text: "Brings back an effect that Leila skips on Radeon cards, which may help when cutscenes are black.",
        cost: "Can crash the game in a cutscene. Turn it off again if that happens.",
      },
      LEILA_AMD_GLASS_PREPASS: {
        title: "Black or flickering car glass on Radeon built-in graphics",
        text: "May help on Radeon graphics built into the processor.",
        cost: "Do not use it on RX 9000 cards.",
      },
      LEILA_NO_TEARING: {
        title: "Tearing in fullscreen",
        text: "Stops the picture splitting into two halves.",
        cost: "Can turn off variable refresh rate, such as G-Sync or FreeSync.",
      },
      LEILA_FG_HUDLESS: {
        title: "Ghosting around menus with frame generation",
        text: "Helps keep menus and the on-screen display sharp when frames are added.",
        cost: "May lower FPS a little.",
      },
    },
  },
  {
    id: "water",
    name: "Water and lighting",
    hint: "Specks, coloured edges, grain and wrong light.",
    fixes: {
      LEILA_WATER_UNWRITTEN: {
        title: "Specks or blue outlines on water",
        text: "May help if stray bright or coloured dots or blue outlines show on water.",
        cost: "The first start after turning it on takes longer.",
      },
      LEILA_FIX_SHORELINE: {
        title: "Coloured edges near water",
        text: "May help with blue, purple or green edges where plants and rocks meet water at dusk or night. Mostly for cards with less than 10 GB of memory.",
        cost: "May use more graphics memory.",
      },
      LEILA_ALIAS_SHARE: {
        title: "Green or red water edges",
        text: "May help with colours bleeding at the waterline. Mostly for cards with less than 10 GB of memory.",
        cost: "Uses about 1.4 GB more graphics memory. Turn it off again if the game stutters.",
      },
      LEILA_SAFE_PICTURE: {
        title: "Grainy water or strange lighting",
        text: "May help if water, reflections or lighting look grainy or wrong. It turns off Leila's own speed-ups for the picture.",
        cost: "Lower FPS, and the first start after turning it on takes much longer.",
      },
    },
  },
  {
    id: "stutter",
    name: "Stutter and speed",
    hint: "Short pauses, slow textures and low graphics memory.",
    fixes: {
      LEILA_KEEP_WORLD_LOAD: {
        title: "Hitches right after loading",
        text: "May make the first moments after loading run smoother.",
        cost: "Uses more memory.",
      },
      LEILA_KEEP_DRAWN_PIPELINES: {
        title: "Hitches when you come back to an area",
        text: "Keeps effects you have already seen ready, so they are less likely to pause the game again.",
        cost: "Uses more memory.",
      },
      LEILA_QUAD_PREWARM: {
        title: "Hitches when things fade in",
        text: "Gets the fade-in look of things ready ahead of time, which may help.",
        cost: "Uses more memory.",
      },
      LEILA_CORES: {
        title: "Stutter on some processors",
        text: "May help on some Ryzen X3D processors by keeping the game's main work on the same cores.",
        cost: "May lower FPS.",
      },
      LEILA_INFLATE_CACHE: {
        title: "Texture pop-in on slow drives",
        text: "Keeps recently loaded textures in memory, so they are not read from the drive again.",
        cost: "Uses up to about 0.8 GB more memory.",
      },
      LEILA_DSTORAGE_CACHE_GB: {
        title: "Stalls when Leila's files are on a hard disk",
        text: "Stops extra texture writes to a hard disk, which may help.",
        cost: "More work for the processor. Leave it off if Leila's files are on an SSD.",
      },
      LEILA_PACK_COPIES: {
        title: "Low graphics memory",
        text: "Saves graphics memory on cards with 4 to 6 GB.",
      },
      LEILA_CVV: {
        title: "NVIDIA cards with Resizable BAR",
        text: "Sends small pieces of data straight to the graphics card, which may help speed. It does nothing when Resizable BAR is off.",
        cost: "Uses a little graphics memory.",
      },
    },
  },
  {
    id: "starting",
    name: "Starting the game",
    hint: "When the game will not open.",
    fixes: {
      LEILA_ALLOW_NO_RT: {
        title: "Will not start on a card without ray tracing",
        text: "Tries to start the game anyway. It may not work on every card.",
        cost: "Weaker lighting, and the game may stall or crash.",
      },
    },
  },
  {
    id: "other",
    name: "Other",
    hint: "Controllers.",
    fixes: {
      LEILA_DS_TRIGGERS: {
        title: "Missing DualSense trigger resistance",
        text: "Turns on trigger resistance when the controller is not detected on its own.",
      },
    },
  },
];
