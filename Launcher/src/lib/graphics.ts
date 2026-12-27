import type { Graphics, Options } from "./api";
import { nearest } from "./options";

export type Choice = { value: string; label: string; rare?: boolean };
export type PictureRow = {
  title: string;
  hint: string;
  keys?: string[];
  choices: Choice[];
  more?: boolean;
};
export type PictureGroup = { name: string; rows: PictureRow[] };

const CONSOLE: Choice = { value: "default", label: "As on console" };
const LOW: Choice = { value: "low", label: "Low" };
const MEDIUM: Choice = { value: "medium", label: "Medium" };
const HIGH: Choice = { value: "high", label: "High" };
const ULTRA: Choice = { value: "ultra", label: "Ultra" };
const LEVELS = [CONSOLE, LOW, MEDIUM, HIGH, ULTRA];
const RAYS = [{ value: "low", label: "As on console" }, MEDIUM, HIGH, ULTRA];
const ON_OFF = [CONSOLE, { value: "off", label: "Off" }, { value: "on", label: "On" }];
const DRAW = "draw_scale";
const OBJECTS = "object_detail_distance";
const DISTANCES: Choice[] = [
  ...["50%", "60%", "70%", "80%", "90%"].map((value) => ({ value, label: value })),
  CONSOLE,
  { value: "1.5", label: "Far" },
  { value: "2", label: "Very far" },
  { value: "4", label: "Farthest" },
  { value: "0.25", label: "Quarter, objects only", rare: true },
  { value: "0.5", label: "Half, objects only", rare: true },
  { value: "0.75", label: "Three quarters, objects only", rare: true },
];
const CROWDS: Choice[] = [
  { value: "0%", label: "None" },
  ...["25%", "40%", "50%", "75%"].map((value) => ({ value, label: value })),
  { value: "default", label: "As in the game" },
  { value: "125%", label: "125%" },
  { value: "150%", label: "150%" },
];
const GRASS = [
  CONSOLE,
  { value: "0.25", label: "Very near" },
  { value: "0.5", label: "Near" },
  { value: "0.75", label: "Medium" },
  { value: "1", label: "Normal" },
  { value: "1.5", label: "Far" },
  { value: "2", label: "Very far" },
  { value: "4", label: "Farthest" },
];
const extra = (id: string, label = "On", off = "As on console"): Choice[] => [{ value: "", label: off }, { value: id, label }];

const SLOW = "Costs speed.";
const LONGER = "The next start takes a little longer after a change.";

export const PICTURE_GROUPS: PictureGroup[] = [
  {
    name: "World detail",
    rows: [
      { title: "Draw distance", hint: `How far away the world is drawn in detail. A lower number also shortens grass and hides small things sooner. Far and above reach only objects, and cost speed and memory.`, keys: [DRAW, OBJECTS], choices: DISTANCES },
      { title: "People on the streets", hint: `How many people walk the streets. Fewer is lighter for your PC, but the city feels emptier. People in missions and parked cars stay.`, keys: ["crowd_density"], choices: CROWDS },
      { title: "Cars on the road", hint: `How many cars drive around. Less is lighter for your PC, but the roads feel emptier. Parked cars and cars in missions stay.`, keys: ["traffic_density"], choices: CROWDS },
      { title: "Grass", hint: `How far away grass and ground plants are drawn, before Draw distance shortens it. Farther costs speed.`, keys: ["grass_lod"], choices: GRASS },
      { title: "Small things far away", hint: `How many small things are drawn in the distance. More of them costs speed.`, keys: ["small_cull_threshold"], choices: [CONSOLE, { value: "2", label: "Fewer" }, { value: "1", label: "Normal" }, { value: "0.5", label: "More" }, { value: "0", label: "All" }] },
      { title: "Trees", hint: `How detailed trees are, near and far away. Higher costs speed.`, keys: ["tree_quality", "imposter_quality"], choices: LEVELS },
      { title: "Rounder trees", hint: `Makes trunks and branches rounder up close. ${SLOW}`, keys: ["tree_tessellation_enabled"], choices: ON_OFF, more: true },
      { title: "Cars in full detail", hint: `How many cars near you are drawn in full detail at once. More costs speed and memory.`, keys: ["vehicle_hd_count"], choices: [CONSOLE, ...["0", "1", "2", "3", "4", "6", "8"].map((value) => ({ value, label: value === "0" ? "None" : value }))], more: true },
      { title: "Damage", hint: "Shows dents, broken glass and torn parts on cars and objects.", keys: ["damage_models_enabled"], choices: ON_OFF, more: true },
      { title: "Ground and surfaces", hint: `How deep and detailed ground, walls, mud and dirt look. Higher costs speed.`, keys: ["tessellation", "deepsurface_quality", "decal_quality", "pom_quality"], choices: LEVELS, more: true },
    ],
  },
  {
    name: "Textures",
    rows: [
      { title: "16x texture filtering", hint: `Keeps roads, pavements and walls sharp farther away with 16x anisotropic filtering. Costs a little speed. ${LONGER}`, choices: extra("sharp-angles", "16x") },
      { title: "Sharp textures at speed", hint: `Keeps textures sharp while you drive fast and brings them in sooner. Loads more at once, so it can cause short hitches and uses more video memory. Best with 8 GB or more.`, choices: extra("fast-textures", "On", "Off") },
      { title: "Decorations", hint: "How sharp painted details like road markings and posters are. Sharper uses more video memory.", keys: ["decoration_texture_shift"], choices: [CONSOLE, { value: "3", label: "Eighth" }, { value: "2", label: "Quarter" }, { value: "1", label: "Half" }, { value: "0", label: "Full" }] },
      { title: "Textures on people and cars", hint: "How soon and how sharply close-up textures load. Higher uses more video memory.", keys: ["texture_streaming_quality", "people_texture_limit", "people_props_texture_limit", "vehicle_texture_limit", "weapon_texture_limit"], choices: LEVELS, more: true },
      { title: "Textures sharpened at once", hint: `How many textures may get sharper in one moment. More brings detail in sooner, but can cause short hitches.`, keys: ["texture_upgrades_a_frame"], choices: [CONSOLE, ...["5", "10", "20", "40"].map((value) => ({ value, label: value }))], more: true },
      { title: "Game's texture number", hint: "Hands the game this number. Most players will see no change.", keys: ["texture_quality"], choices: [{ ...CONSOLE, rare: true }, LOW, MEDIUM, HIGH, ULTRA], more: true },
    ],
  },
  {
    name: "Light",
    rows: [
      { title: "Lighting", hint: `How detailed lamps, headlights and the light of the day are. Higher costs speed.`, keys: ["lighting_quality", "timecycle_quality"], choices: LEVELS },
      { title: "Steadier light", hint: `Stops dark corners from slowly pulsing. Light there follows moving lamps a little later. Costs a little speed. ${LONGER}`, choices: extra("steady-light") },
      { title: "Bounced light and reflections", hint: `How finely light bounces around and shows on shiny things. Costs a lot of speed. Ultra draws reflections at full size, but can show coloured dots on cars and glass, or crash, and the next start takes much longer.`, keys: ["global_illumination_quality", "reflection_quality"], choices: LEVELS, more: true },
      { title: "Light through leaves and cloth", hint: `How well the sun shines through thin things. Higher costs speed.`, keys: ["alpha_transmission"], choices: [CONSOLE, LOW, MEDIUM], more: true },
    ],
  },
  {
    name: "Shadows",
    rows: [
      { title: "Sun shadows", hint: `How sharp the shadows of the sun, grass and hills are. Higher costs speed.`, keys: ["directional_shadow_quality", "shadow_grass_shadows", "world_height_shadow_quality"], choices: LEVELS },
      { title: "Lamp shadows", hint: `How sharp shadows from street lights and headlights are. Higher costs speed.`, keys: ["local_shadow_quality"], choices: LEVELS },
      { title: "Ray-traced moving shadows", hint: `Exact shadows from people and cars that move. ${SLOW}`, keys: ["rt_dynamic_shadows"], choices: ON_OFF },
      { title: "Smoke and fire shadows", hint: `Smoke, dust and fire cast shadows. ${SLOW}`, keys: ["shadow_particle_shadows"], choices: ON_OFF },
      { title: "Leaf-shaped tree shadows", hint: `Trees far away cast the shadow of their leaves instead of flat patches. These shadows are thinner and can shimmer a little. Near trees change only when Ray-traced sun shadows is above the console's level. Costs a little speed. ${LONGER}`, choices: extra("leaf-shadows") },
      { title: "Small sun shadows up close", hint: `Fine shadows where things touch, like under leaves and along edges. Higher costs speed. If square patches show in sunny places, pick Off.`, keys: ["directional_screen_space_shadow_quality"], choices: [CONSOLE, { value: "0", label: "Off" }, { value: "1", label: "Low" }, { value: "2", label: "Medium" }, { value: "3", label: "High" }], more: true },
      { title: "Shadows of see-through things", hint: `How fine the shadows of leaves, glass and other see-through things are. Higher costs speed.`, keys: ["shadow_alpha_shadow_quality"], choices: LEVELS, more: true },
      { title: "Long shadows", hint: `Shadows reach farther, most of all at sunrise and sunset. ${SLOW}`, keys: ["shadow_long_shadows"], choices: ON_OFF, more: true },
      { title: "Coloured shadows", hint: `Shadows through coloured glass take on its colour. ${SLOW}`, keys: ["shadow_alpha_tinted_shadows"], choices: ON_OFF, more: true },
      { title: "Ray-traced sun shadows", hint: `Exact sun shadows. ${SLOW} Above the console's level, hair can glow in sunlight.`, keys: ["rt_directional_shadows"], choices: RAYS, more: true },
      { title: "Ray-traced lamp shadows", hint: `Exact shadows around lamps. ${SLOW} On NVIDIA cards, square patches can show around lights. ${LONGER}`, keys: ["rt_local_shadows"], choices: RAYS, more: true },
      { title: "Ray-traced shadows of far lamps", hint: `Exact shadows around lamps in the distance. ${SLOW}`, keys: ["rt_lod_light_shadows"], choices: ON_OFF, more: true },
      { title: "Soft shadow edges", hint: `Shadows get softer farther from what casts them. ${SLOW} Above Low, square patches can show.`, keys: ["shadow_soft_shadows"], choices: LEVELS, more: true },
      { title: "Shape detail for ray tracing", hint: `How closely ray-traced shadows and reflections follow the real shapes. Higher costs speed and memory.`, keys: ["bvh_quality"], choices: LEVELS, more: true },
      { title: "Close thin lines of light", hint: `Stops thin lines of sun between walls. Dark specks can show on steep surfaces. Does nothing on older cards. ${LONGER}`, choices: extra("closed-shadows"), more: true },
    ],
  },
  {
    name: "Reflections",
    rows: [
      { title: "Mirrors", hint: `How clear mirrors are. Higher costs speed.`, keys: ["mirror_quality"], choices: LEVELS },
      { title: "Contact shadows and shine", hint: `Soft shadows in corners and shine on wet ground. More is smoother and slower.`, keys: ["ssro_sample_count"], choices: [CONSOLE, { value: "1", label: "Low" }, { value: "2", label: "Medium" }, { value: "4", label: "High" }, { value: "8", label: "Ultra" }] },
      { title: "Reflections on glass", hint: `Cleaner makes windows less blocky. Softer also blurs them, and they follow movement later. Costs a little speed. ${LONGER}`, choices: [...extra("clean-glass", "Cleaner"), { value: "clean-glass soft-glass", label: "Softer" }] },
    ],
  },
  {
    name: "Water",
    rows: [
      { title: "Water", hint: `How detailed water is. Higher costs speed.`, keys: ["water_quality"], choices: LEVELS },
      { title: "Water reflections", hint: `How clearly the world shows in water. Higher costs speed.`, keys: ["water_reflection_res"], choices: [CONSOLE, { value: "256x128", label: "Low" }, { value: "512x256", label: "Medium" }, { value: "1024x512", label: "High" }, { value: "2048x1024", label: "Ultra" }] },
      { title: "Water reflects the screen", hint: `Water also reflects the cars, people and lights you can see. ${SLOW}`, keys: ["water_reflection_ssr"], choices: ON_OFF },
      { title: "Light on water and waves", hint: `How finely light and waves show on water. Higher costs speed.`, keys: ["water_lighting_quality", "water_tessellation_quality", "water_simulation_quality", "water_surface_wave_sim_quality"], choices: LEVELS },
    ],
  },
  {
    name: "Fog and particles",
    rows: [
      { title: "Fog and light rays", hint: `How detailed fog, haze and light rays are. Higher costs speed.`, keys: ["volumetrics_quality", "volumetrics_lighting_quality"], choices: LEVELS },
      { title: "Sharp fog and light rays", hint: "Draws fog and light rays at full sharpness. Costs a lot of speed.", keys: ["volumetrics_raymarch_resolution_unclamped"], choices: ON_OFF },
      { title: "Smoke, dust and sparks", hint: `How much smoke, dust and fire you see. Higher costs speed.`, keys: ["particle_quality"], choices: LEVELS },
    ],
  },
  {
    name: "People and hair",
    rows: [
      { title: "Hair", hint: `How full hair and fur are and how naturally they move. Higher costs speed and memory.`, keys: ["hair_gpu_memory_budget", "hair_simulation_quality", "fur_display_quality"], choices: LEVELS },
      { title: "Skin", hint: `How softly light shows through skin. Higher costs speed.`, keys: ["subsurface_scatter_quality"], choices: LEVELS },
      { title: "Hair without sun glow", hint: "Stops hair from glowing when the sun is behind it. Costs a little speed (game version 1.0.2.1 only).", choices: extra("hair-shadows") },
    ],
  },
  {
    name: "Weather",
    rows: [
      { title: "Real rain", hint: `Rain falls and streets get wet when the sky is rainy. The sky may stay sunny unless Changing weather is on. Costs speed while it rains (game version 1.0.2.1 only).`, choices: extra("rain", "On", "Off") },
      { title: "Changing weather", hint: "Changing brings rain, storms and fog back as days pass. For falling rain and wet streets, also turn on Real rain. Seasons follows the season of the story. Be careful with Seasons: it writes the season into your save, and turning it off does not bring the old one back (game version 1.0.2.1 only).", choices: [...extra("changing-weather", "Changing", "Off"), { value: "seasons", label: "Seasons" }] },
    ],
  },
  {
    name: "Finishing",
    rows: [
      { title: "Lens flares", hint: "How sharp the glow around bright lights is.", keys: ["lens_flares_screen_res_div_exponent"], choices: [CONSOLE, { value: "3", label: "Low" }, { value: "2", label: "Medium" }, { value: "1", label: "High" }, { value: "0", label: "Ultra" }], more: true },
    ],
  },
];

export const MENU_EDGES: PictureRow = { title: "Cleaner menu edges in HDR", hint: "Takes away edges and shadows that are too bright around menus and the map.", choices: extra("menu-edges", "On", "Off") };
export const SINGLE_BARS: PictureRow = { title: "Single black bars", hint: "Stops double black bars in cutscenes and behind the pause menu on very wide screens.", choices: extra("single-bars", "On", "Off") };
export const SMALL_TEXT: PictureRow = { title: "Calmer small menu text", hint: "Small letters in menus and on the screen flicker less at 1440p and other sizes below 4K. Changes nothing at 1080p or 4K.", choices: extra("small-text", "On", "Off") };
export const CLEAR_PARTICLES: PictureRow = { title: "Clearer sparks and smoke", hint: "Sparks, smoke and rain leave less of a trail with DLSS, but can shimmer a little more. Does nothing while DLSS Ray Reconstruction is on.", choices: extra("clear-particles", "On", "Off") };
export const MEMORY_BACK: PictureRow = { title: "Give back unused video memory", hint: "When your graphics card is nearly full, memory the game is done with is given back. The picture stays the same. It can cause a short hitch, and does nothing while there is room.", choices: extra("memory-back", "On", "Off") };
export const MEMORY_EASE: PictureRow = { title: "Softer textures when memory is full", hint: "For cards with 6 to 8 GB. While video memory is full, textures get softer, the far ones first. If it stays full, near ones get softer too. Does nothing while there is room.", choices: extra("memory-ease", "On", "Off") };
export const WHOLE_WORLD: PictureRow = { title: "Smoother loading on big cards", hint: "May mean fewer hitches while the world loads. The picture stays the same. Uses up to about 0.4 GB more video memory.", choices: extra("whole-world", "On", "Off") };

const BASE: Record<string, string> = {
  lighting_quality: "high",
  local_shadow_quality: "medium",
  mirror_quality: "medium",
  texture_quality: "high",
  volumetrics_quality: "high",
  water_quality: "high",
  alpha_transmission: "medium",
  bvh_quality: "low",
  hair_gpu_memory_budget: "medium",
  texture_streaming_quality: "high",
  rt_directional_shadows: "low",
  rt_local_shadows: "low",
  tree_quality: "medium",
  water_lighting_quality: "medium",
  imposter_quality: "medium",
  hair_simulation_quality: "medium",
  volumetrics_lighting_quality: "medium",
  water_tessellation_quality: "medium",
  timecycle_quality: "medium",
};

const toSteps = (list: number[]) => list.map((value) => ({ value }));
const STEPS = toSteps([0.25, 0.5, 0.75, 1, 1.5, 2, 4]);
const flag = (v: boolean) => (v ? "on" : "off");

function base(key: string, o: Options): string {
  const g: Graphics = o.graphics;
  switch (key) {
    case "object_detail_distance": return String(nearest(STEPS, g.detailDistance));
    case "grass_lod": return String(nearest(STEPS, g.grass));
    case "small_cull_threshold": return String(nearest(toSteps([0, 0.5, 1, 2, 4]), g.smallObjects));
    case "decoration_texture_shift": return String(g.decorations);
    case "ssro_sample_count": return String(nearest(toSteps([1, 2, 4, 8]), g.ambientOcclusion));
    case "water_reflection_res": return g.waterReflections === "high" ? "1024x512" : g.waterReflections === "medium" ? "512x256" : "256x128";
    case "water_reflection_ssr": return flag(g.screenReflections);
    case "tree_tessellation_enabled": return flag(g.treeTessellation);
    case "damage_models_enabled": return flag(g.damageModels);
    case "rt_dynamic_shadows": return flag(o.rtShadows);
    case "shadow_particle_shadows": return flag(g.particleShadows);
    case "shadow_alpha_tinted_shadows": return flag(g.tintedShadows);
    case "shadow_long_shadows": return flag(g.longShadows);
    case "volumetrics_raymarch_resolution_unclamped": return flag(g.fullVolumetrics);
    case "lens_flares_screen_res_div_exponent": return o.preset === "max" ? "3" : "2";
    default: return BASE[key] ?? "default";
  }
}

const HEIGHTS: Record<string, string> = { low: "0", medium: "1", high: "2", ultra: "3" };

const members = (row: PictureRow) => [...new Set(row.choices.flatMap((c) => c.value.split(" ")).filter(Boolean))];

const allFromGame = (o: Options) => o.graphics.levels?.texture_quality === "default";

function distance(o: Options): string {
  const scale = o.graphics.levels?.[DRAW] ?? "default";
  if (scale !== "default" && scale !== "100%") return scale;
  const objects = o.graphics.levels?.[OBJECTS] ?? base(OBJECTS, o);
  return objects === "1" ? "default" : objects;
}

export function pictureValue(row: PictureRow, o: Options): string {
  if (!row.keys) return members(row).filter((id) => o.graphics.extras?.includes(id)).join(" ");
  if (row.keys[0] === DRAW) return distance(o);
  const value = o.graphics.levels?.[row.keys[0]] ?? base(row.keys[0], o);
  if (row.choices.some((c) => c.value === value)) return value;
  return value === "100%" ? "default" : base(row.keys[0], o);
}

function setDistance(o: Options, value: string): Partial<Graphics> {
  const levels = { ...o.graphics.levels };
  delete levels[DRAW];
  if (value.endsWith("%")) levels[DRAW] = value;
  const objects = value === "default" || value.endsWith("%") ? "1" : value;
  if (objects === "1" && allFromGame(o)) levels[OBJECTS] = "default";
  else if (objects === base(OBJECTS, o)) delete levels[OBJECTS];
  else levels[OBJECTS] = objects;
  return { levels };
}

function asChosen(row: PictureRow, o: Options, value: string, chosen: Record<string, string>): Partial<Graphics> | undefined {
  if (!row.keys || pictureValue(row, { ...o, graphics: { ...o.graphics, levels: chosen } }) !== value) return undefined;
  const levels = { ...o.graphics.levels };
  for (const key of row.keys) {
    if (key in chosen) levels[key] = chosen[key];
    else delete levels[key];
  }
  return { levels };
}

export function setPicture(row: PictureRow, o: Options, value: string, chosen?: Record<string, string>): Partial<Graphics> {
  const back = chosen && asChosen(row, o, value, chosen);
  if (back) return back;
  if (!row.keys) {
    const kept = (o.graphics.extras ?? []).filter((id) => !members(row).includes(id));
    return { extras: [...kept, ...value.split(" ").filter(Boolean)].sort() };
  }
  if (row.keys[0] === DRAW) return setDistance(o, value);
  const levels = { ...o.graphics.levels };
  for (const key of row.keys) {
    if (row.choices === RAYS && value === "low" && allFromGame(o)) levels[key] = "default";
    else if (value === base(row.keys[0], o) || (value === "default" && base(key, o) === "default")) delete levels[key];
    else levels[key] = key === "world_height_shadow_quality" ? HEIGHTS[value] ?? value : value;
  }
  return { levels };
}
