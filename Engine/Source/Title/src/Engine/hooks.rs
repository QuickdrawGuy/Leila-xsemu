#[derive(Debug, Clone, Copy)]
pub struct Function {
    pub rva: usize,
    pub entry: &'static [u8],
    pub rip_relative: &'static [usize],
}

#[derive(Debug, Clone, Copy)]
pub struct Pieces {
    pub create: Function,
    pub lock: Function,
    pub graphics_root_view: Function,
    pub compute_root_view: Function,
    pub bvh_geometry: Function,
    pub uav_alias: Function,
    pub loads: &'static [Load],
    pub calls: PiecesCalls,
    pub globals: PiecesGlobals,
    pub graphics_address_at: usize,
    pub graphics_size_at: usize,
    pub graphics_dirty_at: usize,
    pub graphics_page_at: usize,
    pub compute_address_at: usize,
    pub compute_size_at: usize,
    pub compute_dirty_at: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct Load {
    pub rva: usize,
    pub old: &'static [u8],
    pub new: &'static [u8],
}

#[derive(Debug, Clone, Copy)]
pub struct PiecesCalls {
    pub alloc_gpu_memory: usize,
    pub free_gpu_memory: usize,
    pub wants_d3d_resource: usize,
    pub check_hresult: usize,
    pub view_pool_alloc: usize,
    pub transient_page_release: usize,
    pub plane_layout: usize,
    pub bits_per_element: usize,
    pub new_rw: usize,
    pub alias_make_views: usize,
    pub alias_views_release: usize,
    pub buffer_release: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct PiecesGlobals {
    pub device: usize,
    pub device_main: usize,
    pub resource_iid: usize,
    pub buffer_desc: usize,
    pub window_a: usize,
    pub window_size: usize,
    pub window_b: usize,
    pub placed_vtable: usize,
    pub vertex_vtable: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct StreamedChunks {
    pub place: Function,
    pub release: Function,
    pub release_map: Function,
    pub window_a: usize,
    pub window_size: usize,
    pub window_b: usize,
    pub vertex_copy_fills: [Function; 3],
}

#[derive(Debug, Clone, Copy)]
pub struct WcHeapWrites {
    pub ring_lock: Function,
    pub unlock: Function,
    pub release: Function,
    pub ring_fill: Function,
    pub taken_rings: [Function; 4],
    pub object_rings: [Function; 1],
    pub buffer_release: Function,
    pub watched_rings: WatchedRings,
}

#[derive(Debug, Clone, Copy)]
pub struct WatchedRings {
    pub rings: &'static [usize],
    pub thread_flags: usize,
    pub thread_mask: u8,
    pub live_counter: usize,
    pub snapshot_counter: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct Viewports {
    pub table: usize,
    pub record: usize,
    pub index: [usize; 2],
    pub thread_flags: usize,
    pub thread_mask: u32,
    pub camera: usize,
    pub perspective: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct Capacities {
    pub wc_heap: [(usize, u64); 2],
    pub wc_heap_allocator: usize,
    pub wc_heap_alloc: Function,
    pub wc_heap_free: Function,
    pub alias_pages: [(usize, u8, u32); 2],
    pub alias_page_table: usize,
    pub alias_page_table_uses: [(usize, [u8; 3]); 4],
}

#[derive(Debug, Clone, Copy)]
pub struct RangeAllocator {
    pub slot_ensure: Function,
    pub lock_object: usize,
    pub lock: usize,
    pub unlock: usize,
    pub is_free_node_head: Load,
    pub capacity: usize,
    pub watermark: usize,
    pub head_a: usize,
    pub head_b: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct UpscalerMode {
    pub pick: Function,
    pub caps: usize,
    pub render_size: Function,
    pub reset_sizes: Function,
    pub reset_request: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct CopyBack {
    pub view_init: Function,
    pub views_setup: Function,
    pub target_create: Function,
    pub targets_a_clear: Function,
    pub copy_from_texture: Function,
    pub free_copy_dest: Function,
    pub query_item_create: Function,
    pub query_read: CallSite,
    pub calls: CopyBackCalls,
    pub globals: CopyBackGlobals,
    pub region_sample: Function,
    pub set_b_sample: Function,
    pub set_b: WaterSetB,
    pub set_a_sample: Function,
    pub set_a_pointers: &'static [usize],
}

pub use crate::mips::CallSite;

#[derive(Debug, Clone, Copy)]
pub struct RainHeightRange {
    pub prepare: Function,
    pub reads: [CallSite; 2],
    pub range_at: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct RecordRoom {
    pub laid_out: CallSite,
    pub records: usize,
    pub bytes: usize,
    pub region: usize,
    pub region_size: usize,
    pub seen: &'static [usize],
    pub record: usize,
    pub most: usize,
    pub taken: Function,
    pub none: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct CopyBackCalls {
    pub bits_per_element: usize,
    pub thread_id: usize,
    pub uav_target_create: usize,
    pub uav_target_create_square: usize,
    pub query_item_buffer: usize,
    pub fill_watersystemheightmap: usize,
    pub fill_heightmap_bc7: usize,
    pub fill_rgba8_256x128: usize,
    pub gpu_address: usize,
    pub cmdlist_begin: usize,
    pub free: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct CopyBackGlobals {
    pub region_map_layout: usize,
    pub views: [usize; 3],
    pub query_sampler: usize,
    pub query_scale: usize,
    pub context_list: usize,
    pub context_begin: usize,
    pub tls_thread_id: usize,
    pub tls_thread_id_set: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct WaterSetB {
    pub slot: usize,
    pub kinds: [(usize, usize, usize); 3],
    pub record: usize,
    pub pointers: [usize; 2],
    pub written: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct VideoPlanes {
    pub writeback: Function,
    pub no_textures_at: usize,
    pub state_at: usize,
    pub playing: u8,
    pub set_at: usize,
    pub sets_at: usize,
    pub set_stride: usize,
    pub plane_stride: usize,
    pub sets: u32,
    pub planes: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct MipCounts {
    pub add_entry: Function,
    pub eligible: Function,
    pub lower_caps: Function,
    pub expire: Function,
    pub release: Function,
    pub record_init: Function,
    pub set_band: Function,
    pub slots: usize,
    pub classes: usize,
    pub limits: usize,
    pub starved: usize,
    pub pressure: usize,
    pub reserve: usize,
    pub used: usize,
    pub budget: usize,
    pub step: usize,
    pub view: usize,
    pub scales: usize,
    pub mip_bias: usize,
    pub motion: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct SettingsManager {
    pub apply: Function,
    pub update: Function,
    pub needs_update: Function,
    pub current_at: usize,
    pub pending_flag_at: usize,
    pub restart_flag_at: usize,
    pub set_slot: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct LodScale {
    pub scale: usize,
    pub metres: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct StreamPager {
    pub init: Function,
    pub alloc_map: Function,
    pub free_map: Function,
    pub span_encode: Function,
    pub readback_dest: Function,
    pub readback_calls: ReadbackCalls,
    pub lock: usize,
    pub lock_fn: usize,
    pub unlock_fn: usize,
    pub used: usize,
    pub budget: usize,
    pub starved: usize,
    pub peak: usize,
    pub categories: usize,
    pub pause: usize,
    pub prereserved: usize,
    pub prereserved_size: usize,
    pub window_a: usize,
    pub window_size: usize,
    pub window_b: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct ReadbackCalls {
    pub substitute: usize,
    pub blocks: usize,
    pub bits: usize,
    pub getter: usize,
    pub set_getter: usize,
    pub copy_wanted: usize,
    pub new16: usize,
    pub plain_size: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct GlobalTables {
    pub binds: [Function; 2],
    pub written: usize,
    pub blocks: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct DescriptorTables {
    pub fills: [Function; 2],
    pub objects: usize,
    pub count: usize,
    pub made: usize,
    pub layout_at: usize,
    pub table_at: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct RenderPhases {
    pub invoke: Function,
    pub id: usize,
    pub names: &'static [(u32, &'static str)],
}

#[derive(Debug, Clone, Copy)]
pub struct HeapEvents {
    pub writeback: Function,
    pub flip: Function,
    pub enqueue_lists: Function,
    pub enqueue_batch: Function,
    pub discard_batch: Function,
    pub kick: Function,
    pub kick_async: Function,
    pub end_phase_submit: Function,
    pub material_create: Function,
    pub material_set_param: Function,
    pub material_copy_param: Function,
    pub material_set_texture: Function,
    pub material_rebuild_textures: Function,
    pub material_bind: Function,
    pub hit_record: Function,
    pub hit_table_at: usize,
    pub record_rebuild: Function,
    pub drawpacket_build: Function,
    pub view_finish: Function,
    pub view_items: ViewItems,
    pub frame_heaps: FrameHeapGlobals,
    pub transient: TransientPages,
    pub materials: MaterialInstances,
    pub record_pool: RecordPool,
    pub draw_record_at: usize,
    pub draw_record: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct ViewItems {
    pub view_at: usize,
    pub lists: usize,
    pub list_stride: usize,
    pub count_at: usize,
    pub entries_at: usize,
    pub entry: usize,
    pub entry_entity_at: usize,
    pub skip_at: usize,
    pub skip_bit: u8,
    pub item_count_at: usize,
    pub items_at: usize,
    pub items_most: usize,
    pub item_key_at: usize,
    pub view_shift: u32,
    pub sub_shift: u32,
    pub sub_mask: u32,
    pub lod_lists_at: usize,
    pub lods: usize,
    pub list_entry: usize,
    pub record_count_at: usize,
    pub map: usize,
    pub map_group: usize,
    pub entry_object_at: usize,
    pub pool_at: usize,
    pub pools: usize,
    pub pool_stride_at: usize,
    pub pool_generations_at: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct FrameHeapGlobals {
    pub base: usize,
    pub state: usize,
    pub buffers: usize,
    pub buffer_stride: usize,
    pub buffer_slots: usize,
    pub sizes: usize,
    pub counts: usize,
    pub written_back: [usize; 3],
    pub cards: [usize; 1],
    pub gpupool: usize,
    pub gpupool_size: usize,
    pub frame_count: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct TransientPages {
    pub pool_base: usize,
    pub pool_size: usize,
    pub page_count: usize,
    pub page_size: usize,
    pub batch_entries_at: usize,
    pub entry_next_at: usize,
    pub entry_freed_at: usize,
    pub page_next_at: usize,
    pub page_memory_at: usize,
    pub entry_taken_at: usize,
    pub page_next_taken_at: usize,
    pub page_at: usize,
    pub cursor_at: usize,
    pub left_at: usize,
    pub trim: usize,
    pub context_cmdbuf_at: usize,
    pub submit_flag_at: usize,
    pub submit_flag: u8,
    pub cursors: PageCursors,
}

#[derive(Debug, Clone, Copy)]
pub struct PageCursors {
    pub take: Function,
    pub compute_take: Function,
    pub close: Function,
    pub close_list: Function,
    pub compute_close: Function,
    pub compute_close_list: Function,
    pub compute_cmdbuf_at: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct MaterialInstances {
    pub handles_at: usize,
    pub handle: usize,
    pub stamp_at: usize,
    pub block_count_at: usize,
    pub block_sizes_at: usize,
    pub params_at: usize,
    pub param_stride: usize,
    pub param_block_at: usize,
    pub param_kind_at: usize,
    pub param_constant: u8,
    pub table_slots_at: usize,
    pub table_slot: usize,
    pub view_index_base: usize,
    pub bind_root_at: usize,
    pub bind_view_at: usize,
    pub bind_textures_at: usize,
    pub no_root_constant: u8,
}

#[derive(Debug, Clone, Copy)]
pub struct RecordPool {
    pub rebuild_at: usize,
    pub index_mask: u64,
    pub pool: usize,
    pub records_at: usize,
    pub stride_at: usize,
    pub record: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct Speech {
    pub line_play: Function,
    pub prepare_sound: Function,
    pub prepare_with_dsp: Function,
}

#[derive(Debug, Clone, Copy)]
pub struct AudioMixUnlock {
    pub rva: usize,
    pub bytes: [u8; 6],
    pub tail: usize,
    pub tail_bytes: [u8; 30],
    pub no_output: Function,
}

impl AudioMixUnlock {
    pub fn patched(&self) -> Option<[u8; 6]> {
        let rel = i32::try_from(self.tail as i64 - (self.rva as i64 + 6)).ok()?;
        let mut code = [0x0F, 0x84, 0, 0, 0, 0];
        code[2..].copy_from_slice(&rel.to_le_bytes());
        Some(code)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SpatialAudioInit {
    pub init: Function,
    pub force_stereo_rva: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct FenceWait {
    pub wait: Function,
    pub default_compare: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct Hooks {
    pub blake3: &'static str,
    pub pieces: Option<Pieces>,
    pub streamed: Option<StreamedChunks>,
    pub stream_pager: Option<StreamPager>,
    pub render_phases: Option<RenderPhases>,
    pub render_phases_create: Option<Function>,
    pub ingame_tick: Option<Function>,
    pub post_frame_token: Option<Function>,
    pub fence_wait: Option<FenceWait>,
    pub global_tables: Option<GlobalTables>,
    pub descriptor_tables: Option<DescriptorTables>,
    pub wcheap: Option<WcHeapWrites>,
    pub upscaler_mode: Option<UpscalerMode>,
    pub capacities: Option<Capacities>,
    pub range_allocator: Option<RangeAllocator>,
    pub subrender: Option<&'static crate::subrender::Subrender>,
    pub viewports: Option<Viewports>,
    pub bvh_alloc: Option<Function>,
    pub bvh_free: Option<Function>,
    pub bvh_arena: Option<usize>,
    pub bvh_alloc_fail: Option<usize>,
    pub view_pool_free: Option<Function>,
    pub stream_band: Option<Function>,
    pub settings: Option<SettingsManager>,
    pub lod_scale: Option<LodScale>,
    pub copy_back: Option<CopyBack>,
    pub mip_counts: Option<MipCounts>,
    pub video_planes: Option<VideoPlanes>,
    pub heap_events: Option<HeapEvents>,
    pub rain_height_range: Option<RainHeightRange>,
    pub speech: Option<Speech>,
    pub record_room: Option<RecordRoom>,
    pub audio_mix_unlock: Option<AudioMixUnlock>,
    pub spatial_audio_init: Option<SpatialAudioInit>,
    pub gi_cycle: Option<Load>,
    pub population: Option<Population>,
    pub first_person: Option<FirstPerson>,
    pub turn_limit: Option<Load>,
    pub constant_alignments: &'static [usize],
}

#[derive(Debug, Clone, Copy)]
pub struct Population {
    pub people_limit: Function,
    pub people_walking: Function,
    pub people_standing: Function,
    pub vehicles_driving: Function,
}

const HOOKS: &[Hooks] = &[Hooks {
    blake3: "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
    fence_wait: Some(FenceWait {
        wait: Function {
            rva: 0x4FB_0AD0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x58],
            rip_relative: &[],
        },
        default_compare: 0x10_A330,
    }),
    constant_alignments: &[0x4D9_F530, 0x4EE_CCD0, 0x3_78DD, 0x4_C11D, 0x248_D6ED, 0x248_D79D],
    pieces: Some(Pieces {
        create: Function {
            rva: 0x006_DC20,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56],
            rip_relative: &[],
        },
        lock: Function {
            rva: 0x512_1690,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        graphics_root_view: Function {
            rva: 0x4F8_0240,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        compute_root_view: Function {
            rva: 0x248_FF90,
            entry: &[0x4C, 0x8B, 0x0D, 0x29, 0xDB, 0x98, 0x07],
            rip_relative: &[3],
        },
        bvh_geometry: Function {
            rva: 0x4EE_0430,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56],
            rip_relative: &[],
        },
        uav_alias: Function {
            rva: 0x06E_B570,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        loads: &[
            Load { rva: 0x003_3EF9, old: &[0x48, 0x8B, 0x50, 0x18], new: &[0x48, 0x8B, 0x50, 0x38] },
            Load { rva: 0x003_433E, old: &[0x49, 0x8B, 0x51, 0x18], new: &[0x49, 0x8B, 0x51, 0x38] },
            Load { rva: 0x09D_3995, old: &[0x48, 0x8B, 0x50, 0x18], new: &[0x48, 0x8B, 0x50, 0x38] },
            Load { rva: 0x0EF_5F6F, old: &[0x48, 0x8B, 0x50, 0x18], new: &[0x48, 0x8B, 0x50, 0x38] },
            Load { rva: 0x142_01C5, old: &[0x48, 0x8B, 0x56, 0x18], new: &[0x48, 0x8B, 0x56, 0x38] },
            Load { rva: 0x39D_B069, old: &[0x49, 0x8B, 0x57, 0x18], new: &[0x49, 0x8B, 0x57, 0x38] },
            Load { rva: 0x39D_B2F6, old: &[0x48, 0x8B, 0x57, 0x18], new: &[0x48, 0x8B, 0x57, 0x38] },
            Load { rva: 0x3A0_0EFC, old: &[0x48, 0x8B, 0x50, 0x18], new: &[0x48, 0x8B, 0x50, 0x38] },
            Load { rva: 0x43C_5937, old: &[0x49, 0x8B, 0x54, 0x24, 0x18], new: &[0x49, 0x8B, 0x54, 0x24, 0x38] },
            Load { rva: 0x4B9_5C27, old: &[0x48, 0x8B, 0x57, 0x18], new: &[0x48, 0x8B, 0x57, 0x38] },
            Load { rva: 0x4E9_6CBB, old: &[0x48, 0x8B, 0x50, 0x18], new: &[0x48, 0x8B, 0x50, 0x38] },
            Load { rva: 0x4F8_01C6, old: &[0x48, 0x8B, 0x50, 0x18], new: &[0x48, 0x8B, 0x50, 0x38] },
            Load { rva: 0x325_A33B, old: &[0x48, 0x8B, 0x50, 0x18], new: &[0x48, 0x8B, 0x50, 0x38] },
        ],
        calls: PiecesCalls {
            alloc_gpu_memory: 0x247_4690,
            free_gpu_memory: 0x010_86B0,
            wants_d3d_resource: 0x55A_C2B0,
            check_hresult: 0x4E9_B660,
            view_pool_alloc: 0x006_DE60,
            transient_page_release: 0x4DA_9F50,
            plane_layout: 0x512_1980,
            bits_per_element: 0x4D9_F3C0,
            new_rw: 0x06E_BAA0,
            alias_make_views: 0x06E_B6B0,
            alias_views_release: 0x119_0230,
            buffer_release: 0x4FA_F600,
        },
        globals: PiecesGlobals {
            device: 0x75D_F048,
            device_main: 0x875_9D00,
            resource_iid: 0x63F_A690,
            buffer_desc: 0x615_C080,
            window_a: 0x9E1_DAC0,
            window_size: 0x9E1_DAC8,
            window_b: 0x9E1_DAD0,
            placed_vtable: 0x61E_0350,
            vertex_vtable: 0x65F_6FB0,
        },
        graphics_address_at: 0xDA40,
        graphics_size_at: 0xDA60,
        graphics_dirty_at: 0x24,
        graphics_page_at: 0x4_7A00,
        compute_address_at: 0xDAC0,
        compute_size_at: 0xDAE0,
        compute_dirty_at: 0x1_252C,
    }),
    streamed: Some(StreamedChunks {
        place: Function {
            rva: 0x50F_75C0,
            entry: &[0x48, 0x8B, 0x05, 0xF9, 0x64, 0xD2, 0x04],
            rip_relative: &[3],
        },
        release: Function {
            rva: 0x4F8_EB60,
            entry: &[0x48, 0x81, 0xEC, 0x98, 0x00, 0x00, 0x00],
            rip_relative: &[],
        },
        release_map: Function {
            rva: 0x4F8_EA40,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        window_a: 0x9E1_DAC0,
        window_size: 0x9E1_DAC8,
        window_b: 0x9E1_DAD0,
        vertex_copy_fills: [
            Function { rva: 0x9B_1CC0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], rip_relative: &[] },
            Function { rva: 0xF8_33E0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], rip_relative: &[] },
            Function { rva: 0x336_1680, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], rip_relative: &[] },
        ],
    }),
    stream_pager: Some(StreamPager {
        init: Function { rva: 0x1E6_C110, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], rip_relative: &[] },
        alloc_map: Function { rva: 0x14_C640, entry: &[0x41, 0x56, 0x56, 0x57, 0x53], rip_relative: &[] },
        free_map: Function { rva: 0x4F8_ED40, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
        span_encode: Function { rva: 0x4FF_D920, entry: &[0x41, 0x56, 0x56, 0x57, 0x53], rip_relative: &[] },
        readback_dest: Function {
            rva: 0x97_99E0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
        readback_calls: ReadbackCalls {
            substitute: 0x248_4B20,
            blocks: 0x515_1F10,
            bits: 0x4D9_F3C0,
            getter: 0x97_9BC0,
            set_getter: 0x19_C380,
            copy_wanted: 0x4F6_68F0,
            new16: 0x4F9_7130,
            plain_size: 0x97_9820,
        },
        lock: 0x71B_FAD8,
        lock_fn: 0x4B40,
        unlock_fn: 0x4D9_DAB0,
        used: 0x98D_26D8,
        budget: 0x9C3_E060,
        starved: 0x98D_26D0,
        peak: 0x75D_DB98,
        categories: 0x98D_26E0,
        pause: 0x744_6278,
        prereserved: 0x71B_F970,
        prereserved_size: 0x71B_F980,
        window_a: 0x9E1_DAC0,
        window_size: 0x9E1_DAC8,
        window_b: 0x9E1_DAD0,
    }),
    render_phases_create: Some(Function { rva: 0x1D8_7EF0, entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57], rip_relative: &[] }),
    ingame_tick: Some(Function { rva: 0x81_2620, entry: &[0x56, 0x48, 0x83, 0xEC, 0x30], rip_relative: &[] }),
    post_frame_token: Some(Function {
        rva: 0x248_44D0,
        entry: &[0x48, 0x83, 0xEC, 0x58, 0x48, 0x8B, 0x05, 0x2D, 0x9E, 0x86, 0x04],
        rip_relative: &[7],
    }),
    render_phases: Some(RenderPhases {
        invoke: Function { rva: 0x43C_3890, entry: &[0x8B, 0x51, 0x18, 0x48, 0x8B, 0x41, 0x08], rip_relative: &[] },
        id: 0x1C,
        names: &[
            (1, "lighting"),
            (2, "radar"),
            (6, "video"),
            (7, "script"),
            (9, "trees"),
            (10, "scene"),
            (11, "scene, water"),
            (15, "scene, post effects"),
            (17, "water surface"),
            (18, "reflection map"),
            (19, "indirect lighting"),
            (21, "paraboloid shadows"),
            (22, "cascade shadows"),
            (23, "cascade shadows 0"),
            (24, "cascade shadows 1"),
            (25, "cascade shadows 2"),
            (26, "cascade shadows 3"),
            (29, "phone"),
            (30, "hud"),
            (31, "front end"),
            (32, "preamble"),
            (33, "terrain virtual texture"),
            (34, "height map"),
            (35, "g-buffer"),
            (36, "sky and environment prepass"),
            (38, "ped damage"),
            (40, "rain update"),
            (41, "rain collision map"),
            (43, "mirror reflection"),
            (44, "trail map"),
            (45, "meshlet flush"),
            (46, "ray-traced local shadows"),
            (47, "ray-traced directional shadows"),
            (48, "hair cascade shadows"),
            (59, "lens distortion"),
            (62, "begin of the frame's draws"),
            (64, "end of the frame's draws"),
            (65, "g-buffer, depth prepass"),
            (66, "g-buffer, first"),
            (67, "g-buffer, opaque"),
            (69, "g-buffer, batch lod"),
            (70, "g-buffer, lod"),
            (73, "g-buffer, cutout"),
            (74, "g-buffer, decals"),
            (76, "g-buffer, trees"),
            (77, "g-buffer, grass"),
            (78, "g-buffer, ray-tracing structures"),
            (79, "g-buffer, hair"),
            (82, "g-buffer, last"),
        ],
    }),
    global_tables: Some(GlobalTables {
        binds: [
            Function { rva: 0x4D_5880, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], rip_relative: &[] },
            Function { rva: 0x10_2830, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], rip_relative: &[] },
        ],
        written: 0x765_1190,
        blocks: 62,
    }),
    descriptor_tables: Some(DescriptorTables {
        fills: [
            Function { rva: 0x4D9_EFD0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], rip_relative: &[] },
            Function { rva: 0x4EE_C8E0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], rip_relative: &[] },
        ],
        objects: 0x765_0D90,
        count: 124,
        made: 0x765_118C,
        layout_at: 8,
        table_at: 0x10,
    }),
    wcheap: Some(WcHeapWrites {
        ring_lock: Function {
            rva: 0x512_1550,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        unlock: Function {
            rva: 0x4E8_ABE0,
            entry: &[0x49, 0x89, 0xC8, 0x48, 0x8B, 0x49, 0x10],
            rip_relative: &[],
        },
        release: Function {
            rva: 0x4FA_FE10,
            entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        ring_fill: Function {
            rva: 0x249_59D0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54],
            rip_relative: &[],
        },
        taken_rings: [
            Function {
                rva: 0x5D1_58A0,
                entry: &[0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0x80, 0x00, 0x00, 0x00],
                rip_relative: &[],
            },
            Function {
                rva: 0x22_C990,
                entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
                rip_relative: &[],
            },
            Function {
                rva: 0x15E_1170,
                entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x60],
                rip_relative: &[],
            },
            Function {
                rva: 0xCB_C970,
                entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x50],
                rip_relative: &[],
            },
        ],
        object_rings: [
            Function {
                rva: 0xCB_BFE0,
                entry: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x58],
                rip_relative: &[],
            },
        ],
        buffer_release: Function {
            rva: 0x4FA_FDB0,
            entry: &[0x56, 0x48, 0x83, 0xEC, 0x40],
            rip_relative: &[],
        },
        watched_rings: WatchedRings {
            rings: &[0x7BE_0328, 0xAB5_6208],
            thread_flags: 0x12D8,
            thread_mask: 6,
            live_counter: 0xABC_E29C,
            snapshot_counter: 0xABC_E2A8,
        },
    }),
    viewports: Some(Viewports {
        table: 0xA94_BBB0,
        record: 0x730,
        index: [0xA21_0D10, 0xA21_0D14],
        thread_flags: 0x12D8,
        thread_mask: 0x26,
        camera: 0xC0,
        perspective: 0x6D0,
    }),
    subrender: Some(&crate::subrender::SUBRENDER),
    capacities: Some(Capacities {
        wc_heap: [(0x618_6268, 0x4FD0_0000), (0x618_62B8, 0x8970_0000)],
        wc_heap_allocator: 0x71C_2808,
        wc_heap_alloc: Function {
            rva: 0x221_A620,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28],
            rip_relative: &[],
        },
        wc_heap_free: Function { rva: 0x53E_A000, entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20], rip_relative: &[] },
        alias_pages: [(0x1D4_88AC, 0xB8, 0x1290), (0x1D4_88B1, 0xBE, 0x2C60)],
        alias_page_table: 0x75E_AEE0,
        alias_page_table_uses: [
            (0x247_3FA1, [0x4C, 0x8D, 0x1D]),
            (0x247_4079, [0x4C, 0x8D, 0x1D]),
            (0x247_40EC, [0x4C, 0x8D, 0x1D]),
            (0x5EB_278D, [0x4C, 0x8D, 0x05]),
        ],
    }),
    range_allocator: Some(RangeAllocator {
        slot_ensure: Function {
            rva: 0xBC_0380,
            entry: &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x41, 0x8B, 0x68, 0x04, 0x4C, 0x89, 0xC7],
            rip_relative: &[],
        },
        lock_object: 0x76B_8E70,
        lock: 0x4B40,
        unlock: 0x4D9_DAB0,
        is_free_node_head: Load {
            rva: 0xAD_52DB,
            old: &[0x66, 0x39, 0x0D, 0x4E, 0x9D, 0x5B, 0x08, 0x74, 0x0A],
            new: &[0x66, 0x39, 0x0D, 0x4E, 0x9D, 0x5B, 0x08, 0x76, 0x0A],
        },
        capacity: 0x908_F01C,
        watermark: 0x908_F02E,
        head_a: 0x908_F030,
        head_b: 0x908_F032,
    }),
    upscaler_mode: Some(UpscalerMode {
        pick: Function {
            rva: 0x7E_93F0,
            entry: &[0x48, 0x83, 0xEC, 0x28, 0x80, 0x3D, 0x6D, 0xF0, 0x3A, 0x07, 0x00],
            rip_relative: &[6],
        },
        caps: 0x7B9_846C,
        render_size: Function {
            rva: 0x28E_F680,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        reset_sizes: Function {
            rva: 0x261_92A0,
            entry: &[0x56, 0x48, 0x81, 0xEC, 0x10, 0x02, 0x00, 0x00],
            rip_relative: &[],
        },
        reset_request: 0x75D_E420,
    }),
    bvh_alloc: Some(Function { rva: 0x56A_BF90, entry: &[0x48, 0x83, 0xEC, 0x28, 0xB2, 0x01], rip_relative: &[] }),
    bvh_free: Some(Function { rva: 0xBF_AFB0, entry: &[0x56, 0x48, 0x83, 0xEC, 0x20], rip_relative: &[] }),
    bvh_arena: Some(0x842_0808),
    bvh_alloc_fail: Some(0x840_DB20),
    view_pool_free: Some(Function {
        rva: 0x4FB_0580,
        entry: &[0x48, 0x89, 0xC8, 0x48, 0x2B, 0x05, 0x5E, 0x6F, 0x63, 0x02],
        rip_relative: &[6],
    }),
    stream_band: Some(Function { rva: 0x4F5_0520, entry: &[0x45, 0x85, 0xC0, 0x74, 0x2C], rip_relative: &[] }),
    settings: Some(SettingsManager {
        apply: Function {
            rva: 0x1D7_0C40,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
        update: Function { rva: 0xCA_B420, entry: &[0x56, 0x48, 0x83, 0xEC, 0x20], rip_relative: &[] },
        needs_update: Function { rva: 0x4F_6C90, entry: &[0x8B, 0x91, 0x40, 0x08, 0x00, 0x00, 0xB0, 0x01], rip_relative: &[] },
        current_at: 0x848,
        pending_flag_at: 0x2488,
        restart_flag_at: 0x248B,
        set_slot: 0x40,
    }),
    lod_scale: Some(LodScale { scale: 0x0A15_E200, metres: 0x06B5_20B0 }),
    copy_back: Some(CopyBack {
        view_init: Function { rva: 0x1FE_2E30, entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20], rip_relative: &[] },
        views_setup: Function { rva: 0x4F4_1850, entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53], rip_relative: &[] },
        target_create: Function { rva: 0x291_3410, entry: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x38], rip_relative: &[] },
        targets_a_clear: Function {
            rva: 0x5EB_EA10,
            entry: &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x63, 0x05, 0xBD, 0x57, 0x7F, 0x01],
            rip_relative: &[],
        },
        copy_from_texture: Function { rva: 0x97_9650, entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30], rip_relative: &[] },
        free_copy_dest: Function { rva: 0x1F7_9130, entry: &[0x56, 0x48, 0x83, 0xEC, 0x20], rip_relative: &[] },
        query_item_create: Function { rva: 0x292_60E0, entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30], rip_relative: &[] },
        query_read: CallSite { rva: 0x149_1356, bytes: [0xE8, 0xE5, 0x15, 0xB4, 0x03] },
        calls: CopyBackCalls {
            bits_per_element: 0x4D9_F3C0,
            thread_id: 0x63F0,
            uav_target_create: 0x291_34E0,
            uav_target_create_square: 0x291_34B0,
            query_item_buffer: 0x1FB_66C0,
            fill_watersystemheightmap: 0xB_4760,
            fill_heightmap_bc7: 0xB_46E0,
            fill_rgba8_256x128: 0xB_4670,
            gpu_address: 0x4EC_C8F0,
            cmdlist_begin: 0x18_8430,
            free: 0x4D9_C130,
        },
        globals: CopyBackGlobals {
            region_map_layout: 0x7EC_8940,
            views: [0x7ED_03D0, 0x7EC_8950, 0x7ED_0410],
            query_sampler: 0x7EC_8678,
            query_scale: 0xA91_D740,
            context_list: 0x1_27C8,
            context_begin: 0x1_2780,
            tls_thread_id: 0x1438,
            tls_thread_id_set: 0x1440,
        },
        region_sample: Function { rva: 0x51D_CFF0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], rip_relative: &[] },
        set_b_sample: Function { rva: 0x4_7640, entry: &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53], rip_relative: &[] },
        set_b: WaterSetB {
            slot: 0x7B9_9A38,
            kinds: [(0x7B9_96B0, 0x40, 1), (0x7B9_9770, 0x78, 2), (0x7B9_98D8, 0x40, 1)],
            record: 0x38,
            pointers: [0x10, 0x28],
            written: 0x30,
        },
        set_a_sample: Function { rva: 0x124_E100, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
        set_a_pointers: &[0x20, 0x38, 0x60, 0x78, 0xA0, 0xB8],
    }),
    mip_counts: Some(MipCounts {
        add_entry: Function { rva: 0xF_CFB0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
        eligible: Function { rva: 0xF_CF00, entry: &[0x56, 0x57, 0x81, 0xE1, 0xFF, 0x0F, 0x00, 0x00], rip_relative: &[] },
        lower_caps: Function { rva: 0x3E4_5000, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
        expire: Function { rva: 0x4E4_63F0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
        release: Function { rva: 0x4E3_AF50, entry: &[0x56, 0x48, 0x83, 0xEC, 0x20], rip_relative: &[] },
        record_init: Function { rva: 0x51A_C1F0, entry: &[0x41, 0x56, 0x56, 0x57, 0x55], rip_relative: &[] },
        set_band: Function { rva: 0x4DA_C230, entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57], rip_relative: &[] },
        slots: 0x9C3_E108,
        classes: 0x9C3_E1D0,
        limits: 0x9C3_E1C0,
        starved: 0x98D_26D0,
        pressure: 0x98C_C2A6,
        reserve: 0x98C_C298,
        used: 0x98D_26D8,
        budget: 0x9C3_E060,
        step: 0xAB5_D020,
        view: 0x712_8818,
        scales: 0x712_8834,
        mip_bias: 0x75B_3120,
        motion: 0x98D_7800,
    }),
    video_planes: Some(VideoPlanes {
        writeback: Function { rva: 0x532_F140, entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20], rip_relative: &[] },
        no_textures_at: 408,
        state_at: 452,
        playing: 9,
        set_at: 108,
        sets_at: 112,
        set_stride: 80,
        plane_stride: 16,
        sets: 3,
        planes: 5,
    }),
    heap_events: Some(HeapEvents {
        writeback: Function { rva: 0x4E4_B670, entry: &[0x48, 0x8D, 0x44, 0x0A, 0xFF], rip_relative: &[] },
        flip: Function { rva: 0x267_84B0, entry: &[0x0F, 0xB6, 0x05, 0x4D, 0x5E, 0x13, 0x05], rip_relative: &[3] },
        enqueue_lists: Function { rva: 0x2A_42D0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
        enqueue_batch: Function { rva: 0x60_7530, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
        discard_batch: Function { rva: 0x1F_6130, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
        kick: Function { rva: 0x5_7300, entry: &[0x41, 0x57, 0x41, 0x56, 0x56], rip_relative: &[] },
        kick_async: Function { rva: 0x9_4460, entry: &[0x41, 0x57, 0x41, 0x56, 0x56], rip_relative: &[] },
        end_phase_submit: Function { rva: 0x6_0780, entry: &[0x56, 0x53, 0x48, 0x83, 0xEC, 0x28], rip_relative: &[] },
        material_create: Function { rva: 0x4F9_66A0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
        material_set_param: Function { rva: 0x4F9_6890, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
        material_copy_param: Function { rva: 0x128_08C0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54], rip_relative: &[] },
        material_set_texture: Function { rva: 0x4F6_69B0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54], rip_relative: &[] },
        material_rebuild_textures: Function { rva: 0x249_A790, entry: &[0x55, 0x41, 0x57, 0x41, 0x56], rip_relative: &[] },
        material_bind: Function { rva: 0x4DA_8BD0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
        hit_record: Function { rva: 0x4EE_0570, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
        hit_table_at: 64,
        record_rebuild: Function { rva: 0x4F3_F640, entry: &[0x41, 0x56, 0x56, 0x57, 0x53], rip_relative: &[] },
        drawpacket_build: Function { rva: 0x35A_3B80, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
        view_finish: Function { rva: 0x3_1890, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
        view_items: ViewItems {
            view_at: 0x184,
            lists: 0x856_3F08,
            list_stride: 16,
            count_at: 4,
            entries_at: 8,
            entry: 24,
            entry_entity_at: 8,
            skip_at: 0x33C,
            skip_bit: 4,
            item_count_at: 0x2B0,
            items_at: 0x160,
            items_most: 23,
            item_key_at: 0xA0,
            view_shift: 25,
            sub_shift: 23,
            sub_mask: 3,
            lod_lists_at: 0x28,
            lods: 4,
            list_entry: 4,
            record_count_at: 32,
            map: 0x876_FC48,
            map_group: 0x90,
            entry_object_at: 0,
            pool_at: 0x30,
            pools: 0xABB_E7C0,
            pool_stride_at: 8,
            pool_generations_at: 0x28,
        },
        frame_heaps: FrameHeapGlobals {
            base: 0x77A_E310,
            state: 0x77A_E340,
            buffers: 0x77A_E1D0,
            buffer_stride: 0x18,
            buffer_slots: 3,
            sizes: 0x77A_E260,
            counts: 0x77A_E280,
            written_back: [1, 2, 3],
            cards: [4],
            gpupool: 0x77A_E390,
            gpupool_size: 0x77A_E398,
            frame_count: 0x689_1A00,
        },
        transient: TransientPages {
            pool_base: 0x75D_F1B8,
            pool_size: 0x75D_F1D0,
            page_count: 0x75D_F1C8,
            page_size: 0x75D_F1CC,
            batch_entries_at: 0x58,
            entry_next_at: 0x70,
            entry_freed_at: 0x68,
            page_next_at: 0x38,
            page_memory_at: 0x10,
            entry_taken_at: 0x60,
            page_next_taken_at: 0x30,
            page_at: 0x88,
            cursor_at: 0x90,
            left_at: 0x98,
            trim: 0x80,
            context_cmdbuf_at: 0x1_2780,
            submit_flag_at: 0xC,
            submit_flag: 1,
            cursors: PageCursors {
                take: Function { rva: 0x49B0, entry: &[0x41, 0x57, 0x41, 0x56, 0x56], rip_relative: &[] },
                compute_take: Function { rva: 0x3_1B90, entry: &[0x41, 0x57, 0x41, 0x56, 0x56], rip_relative: &[] },
                close: Function { rva: 0x4DA_A110, entry: &[0x56, 0x53, 0x48, 0x83, 0xEC, 0x28], rip_relative: &[] },
                close_list: Function { rva: 0x7270, entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20], rip_relative: &[] },
                compute_close: Function { rva: 0x4FB_3B70, entry: &[0x56, 0x48, 0x83, 0xEC, 0x30], rip_relative: &[] },
                compute_close_list: Function {
                    rva: 0x10_E0B0,
                    entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
                    rip_relative: &[],
                },
                compute_cmdbuf_at: 0x1_2300,
            },
        },
        materials: MaterialInstances {
            handles_at: 0x30,
            handle: 16,
            stamp_at: 8,
            block_count_at: 0,
            block_sizes_at: 24,
            params_at: 80,
            param_stride: 16,
            param_block_at: 8,
            param_kind_at: 12,
            param_constant: 3,
            table_slots_at: 3325,
            table_slot: 4,
            view_index_base: 0xA94_3AA8,
            bind_root_at: 0,
            bind_view_at: 1,
            bind_textures_at: 2,
            no_root_constant: 0xFF,
        },
        record_pool: RecordPool {
            rebuild_at: 16,
            index_mask: 0x3F_FFFF,
            pool: 0x8F2_37C8,
            records_at: 16,
            stride_at: 32,
            record: 48,
        },
        draw_record_at: 0x60,
        draw_record: 92,
    }),
    rain_height_range: Some(RainHeightRange {
        prepare: Function { rva: 0x200_E050, entry: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x38], rip_relative: &[] },
        reads: [
            CallSite { rva: 0x359_DEFD, bytes: [0xE8, 0x2E, 0xB5, 0xC0, 0xFD] },
            CallSite { rva: 0x359_DF10, bytes: [0xE8, 0x1B, 0xB5, 0xC0, 0xFD] },
        ],
        range_at: 0xF50,
    }),
    speech: Some(Speech {
        line_play: Function { rva: 0x1AA_9BB0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
        prepare_sound: Function { rva: 0x2A9_B810, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54], rip_relative: &[] },
        prepare_with_dsp: Function { rva: 0x2A9_C100, entry: &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53], rip_relative: &[] },
    }),
    record_room: Some(RecordRoom {
        laid_out: CallSite { rva: 0xCB_A720, bytes: [0xE8, 0x4B, 0xDA, 0x00, 0x00] },
        records: 0x77A_E2F8,
        bytes: 0x77A_E300,
        region: 0x77A_EB08,
        region_size: 0x77A_EB18,
        seen: &[49_283_072],
        record: 48,
        most: 40_000,
        taken: Function { rva: 0x4F3_FC06, entry: &[0x89, 0x06, 0x48, 0x89, 0xF8], rip_relative: &[] },
        none: 0x6BA_7C30,
    }),
    audio_mix_unlock: Some(AudioMixUnlock {
        rva: 0x526_7747,
        bytes: [0x0F, 0x84, 0xAE, 0x05, 0x00, 0x00],
        tail: 0x526_7C7F,
        tail_bytes: [
            0x48, 0x89, 0xF9, 0x48, 0x81, 0xC4, 0x68, 0x04, 0x00, 0x00, 0x5B, 0x5D, 0x5F, 0x5E, 0x41, 0x5C, 0x41, 0x5D,
            0x41, 0x5E, 0x41, 0x5F, 0xC5, 0xF8, 0x77, 0xE9, 0x13, 0x5E, 0xB3, 0xFF,
        ],
        no_output: Function { rva: 0x5A6_5430, entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20], rip_relative: &[] },
    }),
    spatial_audio_init: Some(SpatialAudioInit {
        init: Function {
            rva: 0x1E7_F580,
            entry: &[0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        force_stereo_rva: 0x9AE_A534,
    }),
    gi_cycle: Some(Load { rva: 0x22_A4A0, old: &[0xBA, 0x1F, 0x00, 0x00, 0x00], new: &[0xBA, 0x07, 0x00, 0x00, 0x00] }),
    population: Some(Population {
        people_limit: Function {
            rva: 0x4_0580,
            entry: &[0x48, 0x83, 0xEC, 0x48, 0xC5, 0xF8, 0x29, 0x7C, 0x24, 0x30],
            rip_relative: &[],
        },
        people_walking: Function {
            rva: 0x4ED_4F00,
            entry: &[0xC5, 0xFA, 0x10, 0x05, 0x78, 0x09, 0xF0, 0x01],
            rip_relative: &[4],
        },
        people_standing: Function {
            rva: 0xE_9F40,
            entry: &[0xC5, 0xFA, 0x10, 0x05, 0x3C, 0xB9, 0xCE, 0x06],
            rip_relative: &[4],
        },
        vehicles_driving: Function {
            rva: 0x513_F300,
            entry: &[0xC5, 0xFA, 0x10, 0x05, 0x0C, 0x8A, 0x36, 0x05],
            rip_relative: &[4],
        },
    }),
    first_person: Some(FirstPerson {
        select: Function { rva: 0x83_17A0, entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53], rip_relative: &[] },
        view_state: 0x507_3C20,
        view_mode_at: 0x98,
    }),
    turn_limit: Some(Load { rva: 0x87_52D4, old: &[0x0F, 0x87, 0x26, 0x03, 0x00, 0x00], new: &[0x90; 6] }),
}];

#[derive(Debug, Clone, Copy)]
pub struct FirstPerson {
    pub select: Function,
    pub view_state: usize,
    pub view_mode_at: usize,
}

pub fn hooks(blake3_hex: &str) -> Option<&'static Hooks> {
    HOOKS.iter().find(|h| h.blake3.eq_ignore_ascii_case(blake3_hex))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_room_names_the_frame_heaps_layout() {
        let room = hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93").unwrap().record_room.unwrap();
        let [op, rel @ ..] = room.laid_out.bytes;
        assert_eq!(op, 0xE8);
        assert_eq!((room.laid_out.rva + 5).checked_add_signed(i32::from_le_bytes(rel) as isize), Some(0xCC_8170));
        assert_eq!(8 + room.most * 4, 0x2_7108);
        assert!(room.most < 0x1_FFFF);
    }

    #[test]
    fn the_audio_mix_early_return_goes_to_the_unlocking_exit() {
        for h in HOOKS {
            let Some(p) = h.audio_mix_unlock else { continue };
            let next = p.rva as i64 + 6;
            let old = i32::from_le_bytes(p.bytes[2..].try_into().unwrap()) as i64;
            assert_eq!(p.bytes[..2], [0x0F, 0x84], "a je rel32");
            assert!(next + old > p.tail as i64, "the plain epilogue follows the unlocking exit");
            let new = p.patched().expect("in reach");
            assert_eq!(new[..2], [0x0F, 0x84]);
            let rel = i32::from_le_bytes(new[2..].try_into().unwrap()) as i64;
            assert_eq!(next + rel, p.tail as i64);
        }
        let p = hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
            .and_then(|h| h.audio_mix_unlock)
            .expect("the build's entry");
        assert_eq!(p.patched(), Some([0x0F, 0x84, 0x32, 0x05, 0x00, 0x00]));
    }

    #[test]
    fn the_turn_limit_is_a_ja_made_nops_of_its_length() {
        for h in HOOKS {
            let Some(l) = h.turn_limit else { continue };
            assert_eq!(l.old.len(), l.new.len());
            assert_eq!(l.old[..2], [0x0F, 0x87], "a ja rel32");
            assert!(l.new.iter().all(|&b| b == 0x90));
        }
        let l = hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
            .and_then(|h| h.turn_limit)
            .expect("1.0.2.1 turn_limit entry");
        assert_eq!(l.rva, 0x87_52D4);
        assert_eq!(l.old, [0x0F, 0x87, 0x26, 0x03, 0x00, 0x00]);
    }

    #[test]
    fn the_population_functions_are_whole_instructions_at_their_own_places() {
        for p in HOOKS.iter().filter_map(|h| h.population) {
            let all = [p.people_limit, p.people_walking, p.people_standing, p.vehicles_driving];
            for (i, f) in all.iter().enumerate() {
                assert!(all[..i].iter().all(|g| g.rva != f.rva), "{:#x} twice", f.rva);
                match f.rip_relative {
                    [] => assert_eq!(f.entry[..4], [0x48, 0x83, 0xEC, 0x48], "sub rsp, 48h"),
                    at => assert_eq!((at, &f.entry[..4], f.entry.len()), (&[4][..], &[0xC5, 0xFA, 0x10, 0x05][..], 8)),
                }
            }
        }
    }

    #[test]
    fn the_light_cycle_patch_changes_only_the_mask() {
        for h in HOOKS {
            let Some(l) = h.gi_cycle else { continue };
            assert_eq!((l.old.len(), l.new.len()), (5, 5));
            assert_eq!((l.old[0], l.new[0]), (0xBA, 0xBA), "a mov edx, imm32");
            let mask = |b: &[u8]| u32::from_le_bytes(b[1..].try_into().unwrap());
            assert_eq!(mask(l.old), 31);
            assert_eq!(mask(l.new), 7);
        }
        let l = hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
            .and_then(|h| h.gi_cycle)
            .expect("1.0.2.1 gi_cycle entry");
        assert_eq!(l.rva, 0x22_A4A0);
    }

    #[test]
    fn spatial_audio_init_prologue_meets_detour_invariants() {
        for h in HOOKS {
            let Some(s) = h.spatial_audio_init else { continue };
            assert!(
                (5..=19).contains(&s.init.entry.len()),
                "detour prologue length must be in 5..=19, got {}",
                s.init.entry.len()
            );
            assert!(
                s.init.rip_relative.is_empty(),
                "spatial_audio_init prologue must have no RIP-relative operands"
            );
            assert_ne!(s.force_stereo_rva, 0, "force_stereo_rva must be non-zero");
        }
        let s = hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
            .and_then(|h| h.spatial_audio_init)
            .expect("1.0.2.1 spatial_audio_init entry");
        assert_eq!(s.init.rva, 0x1E7_F580);
        assert_eq!(
            s.init.entry,
            &[0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53]
        );
        assert_eq!(s.force_stereo_rva, 0x9AE_A534);
    }

    #[test]
    fn retail_render_phases_include_decoded_labels_in_sorted_order() {
        let phases = hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
            .and_then(|h| h.render_phases.as_ref())
            .expect("build 1.0.2.1 render phases");
        assert!(phases.names.contains(&(36, "sky and environment prepass")));
        assert!(phases.names.contains(&(67, "g-buffer, opaque")));
        assert!(phases.names.contains(&(78, "g-buffer, ray-tracing structures")));
        for pair in phases.names.windows(2) {
            assert!(pair[0].0 < pair[1].0, "phase IDs must stay strictly sorted and unique");
        }
    }
}
