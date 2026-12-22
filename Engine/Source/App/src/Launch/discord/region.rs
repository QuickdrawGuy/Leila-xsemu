#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionInfo {
    pub name: &'static str,
    pub asset: &'static str,
}

struct Region {
    name: &'static str,
    asset: &'static str,
    x: (f32, f32),
    y: (f32, f32),
}

const REGIONS: &[Region] = &[
    Region { name: "Lowlands", asset: "region_lowlands", x: (-5420.3, -4774.9), y: (1248.7, 1966.5) },
    Region { name: "Tequesta", asset: "region_brickell_key", x: (-628.4, 151.2), y: (-1421.1, -747.5) },
    Region { name: "Foothills", asset: "region_foothills", x: (-1441.9, -599.5), y: (8538.5, 9234.3) },
    Region { name: "Crosstown", asset: "region_midtown", x: (-942.3, -61.8), y: (534.8, 1565.8) },
    Region { name: "Marsh", asset: "region_marsh", x: (-4694.6, -3693.2), y: (-689.0, 470.4) },
    Region { name: "Dalton Island", asset: "region_fisher_island", x: (1302.1, 2378.6), y: (-1764.0, -667.4) },
    Region { name: "North Beaches", asset: "region_north_beaches", x: (29.1, 899.6), y: (5254.7, 6627.1) },
    Region { name: "Lowlands", asset: "region_lowlands", x: (-4708.2, -3775.1), y: (1742.7, 3075.5) },
    Region { name: "Crosstown", asset: "region_midtown", x: (-576.3, 84.9), y: (1395.1, 3326.2) },
    Region { name: "Ocean Beach", asset: "region_south_beach", x: (1199.4, 2259.2), y: (-887.2, 464.2) },
    Region { name: "Port Vice City", asset: "region_port", x: (-180.1, 1580.5), y: (-1012.3, -175.6) },
    Region { name: "Lowlands", asset: "region_lowlands", x: (-6233.1, -4977.4), y: (3642.1, 4815.4) },
    Region { name: "Downtown Vice City", asset: "region_downtown", x: (-1059.0, 42.1), y: (-725.7, 627.6) },
    Region { name: "North Beaches", asset: "region_north_beaches", x: (-2780.5, -1159.8), y: (5296.6, 6225.1) },
    Region { name: "Marsh", asset: "region_marsh", x: (-7525.8, -6293.2), y: (-429.8, 811.1) },
    Region { name: "Keys", asset: "region_keys", x: (-6214.9, -4195.1), y: (-7195.7, -6433.7) },
    Region { name: "Ocean Beach", asset: "region_south_beach", x: (1036.5, 2297.6), y: (292.0, 1570.5) },
    Region { name: "Lowlands", asset: "region_lowlands", x: (-6921.5, -6046.3), y: (2770.5, 4641.1) },
    Region { name: "Foothills", asset: "region_foothills", x: (-2356.4, -1377.8), y: (7893.3, 9770.7) },
    Region { name: "Lowlands", asset: "region_lowlands", x: (-4747.4, -2770.5), y: (4278.5, 5285.8) },
    Region { name: "Keys", asset: "region_keys", x: (-7693.5, -6179.3), y: (-7230.7, -5910.1) },
    Region { name: "Marsh", asset: "region_marsh", x: (-3507.6, -2011.0), y: (-2880.4, -1354.8) },
    Region { name: "Lowlands", asset: "region_lowlands", x: (-2181.4, -703.4), y: (2481.5, 4049.8) },
    Region { name: "Industrial", asset: "region_industrial", x: (-2943.7, -1272.1), y: (227.9, 1651.3) },
    Region { name: "Marsh", asset: "region_marsh", x: (-3442.7, -2079.6), y: (-4307.2, -2466.7) },
    Region { name: "Marsh", asset: "region_marsh", x: (-5558.1, -3866.5), y: (-4019.8, -2512.3) },
    Region { name: "Downtown Vice City", asset: "region_downtown", x: (-1612.9, -384.3), y: (-2851.1, -652.0) },
    Region { name: "Marsh", asset: "region_marsh", x: (-2344.7, -582.1), y: (-4200.7, -2560.4) },
    Region { name: "Suburbs", asset: "region_suburbs", x: (-1925.0, -326.1), y: (410.5, 2259.7) },
    Region { name: "Lowlands", asset: "region_lowlands", x: (-2701.9, -1051.1), y: (3730.6, 5603.0) },
    Region { name: "Foothills", asset: "region_foothills", x: (-8440.8, -6131.1), y: (5206.9, 6577.6) },
    Region { name: "Foothills", asset: "region_foothills", x: (-6007.2, -4221.9), y: (8140.9, 9919.2) },
    Region { name: "Lowlands", asset: "region_lowlands", x: (-8353.9, -6635.8), y: (2693.2, 4571.4) },
    Region { name: "Rialto Islands", asset: "region_venetian_islands", x: (-88.1, 1415.6), y: (-83.0, 2180.6) },
    Region { name: "Lowlands", asset: "region_lowlands", x: (-2812.6, -673.3), y: (1325.7, 2963.2) },
    Region { name: "Lowlands", asset: "region_lowlands", x: (-3849.0, -2115.1), y: (2898.0, 5027.1) },
    Region { name: "Lowlands", asset: "region_lowlands", x: (-4542.2, -2638.1), y: (1614.6, 3631.3) },
    Region { name: "Foothills", asset: "region_foothills", x: (-10040.5, -8498.2), y: (4949.4, 7440.5) },
    Region { name: "Lowlands", asset: "region_lowlands", x: (-6264.5, -4528.6), y: (1708.6, 3960.6) },
    Region { name: "Ambrosia", asset: "region_lowlands", x: (-5378.6, -3044.1), y: (2996.7, 4699.3) },
    Region { name: "North Beaches", asset: "region_north_beaches", x: (-1805.8, -2.9), y: (5086.1, 7334.4) },
    Region { name: "Keys", asset: "region_keys", x: (-2016.6, -275.0), y: (-5213.3, -2720.2) },
    Region { name: "VC International Airport", asset: "region_airport", x: (-3773.4, -1617.7), y: (-1801.6, 357.8) },
    Region { name: "Lowlands", asset: "region_lowlands", x: (-6013.3, -2576.3), y: (4550.6, 6021.0) },
    Region { name: "Catalan Key", asset: "region_virginia_keys", x: (-681.6, 1361.9), y: (-3500.8, -911.4) },
    Region { name: "Lowlands", asset: "region_lowlands", x: (-9867.3, -8251.0), y: (1327.2, 4613.5) },
    Region { name: "Lowlands", asset: "region_lowlands", x: (-8002.4, -5347.1), y: (993.1, 3011.8) },
    Region { name: "Lowlands", asset: "region_lowlands", x: (-8480.9, -5589.7), y: (4295.5, 6218.0) },
    Region { name: "Suburbs", asset: "region_suburbs", x: (-2664.9, -844.5), y: (-2643.4, 551.8) },
    Region { name: "Keys", asset: "region_keys", x: (-3773.9, -1605.1), y: (-7758.2, -4947.5) },
    Region { name: "Lowlands", asset: "region_lowlands", x: (-2798.0, -230.3), y: (2090.7, 4472.0) },
    Region { name: "Marsh", asset: "region_marsh", x: (-5131.5, -2852.8), y: (331.3, 3050.1) },
    Region { name: "Marsh", asset: "region_marsh", x: (-5994.9, -3101.2), y: (-2341.0, -69.6) },
    Region { name: "Capri", asset: "region_marsh", x: (-6831.1, -4434.5), y: (-1109.7, 1705.0) },
    Region { name: "Foothills", asset: "region_foothills", x: (-7640.5, -4767.4), y: (6002.2, 8668.7) },
    Region { name: "Foothills", asset: "region_foothills", x: (-4837.4, -1745.2), y: (7757.6, 10300.5) },
    Region { name: "Keys", asset: "region_keys", x: (-4249.7, -1330.4), y: (-7001.1, -4170.9) },
    Region { name: "North Beach", asset: "region_north_beach", x: (-55.5, 2216.8), y: (1206.9, 5200.1) },
    Region { name: "Waning Sands", asset: "region_north_beaches", x: (-1706.4, 749.2), y: (2406.1, 6171.0) },
    Region { name: "Tallaloko", asset: "region_north_beaches", x: (-3027.2, 1310.5), y: (5878.7, 8650.5) },
    Region { name: "Foothills", asset: "region_foothills", x: (-6029.8, -1883.4), y: (5623.1, 8636.5) },
    Region { name: "Keys", asset: "region_keys", x: (-8811.7, -4786.6), y: (-4260.2, 652.2) },
    Region { name: "Marsh", asset: "region_marsh", x: (-6322.4, -1415.5), y: (-5244.1, -625.7) },
    Region { name: "Open Sea", asset: "region_sea", x: (-13312.0, 5120.0), y: (-9728.0, 11264.0) },
];

pub fn lookup(position: [f32; 3]) -> Option<RegionInfo> {
    lookup_in(REGIONS, position)
}

#[allow(dead_code)]
pub fn name(position: [f32; 3]) -> Option<&'static str> {
    lookup(position).map(|r| r.name)
}

fn lookup_in(regions: &[Region], [x, y, _]: [f32; 3]) -> Option<RegionInfo> {
    regions
        .iter()
        .find(|r| (r.x.0..=r.x.1).contains(&x) && (r.y.0..=r.y.1).contains(&y))
        .map(|r| RegionInfo { name: r.name, asset: r.asset })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_discovery_points_resolve_to_their_areas() {
        let cases = [
            ([-2475.7, -777.7, 8.1], "VC International Airport", "region_airport"),
            ([-248.3, -993.2, 22.6], "Tequesta", "region_brickell_key"),
            ([-511.3, -44.7, 3.4], "Downtown Vice City", "region_downtown"),
            ([1863.5, -1333.8, 29.5], "Dalton Island", "region_fisher_island"),
            ([-4046.0, 7155.7, 67.2], "Foothills", "region_foothills"),
            ([-2065.8, 1031.3, 7.1], "Industrial", "region_industrial"),
            ([-2733.5, -6379.2, 5.4], "Keys", "region_keys"),
            ([-3023.2, 3966.3, 25.4], "Lowlands", "region_lowlands"),
            ([-6883.5, 180.5, 14.4], "Marsh", "region_marsh"),
            ([-233.7, 2322.7, 3.4], "Crosstown", "region_midtown"),
            ([898.4, 3253.3, 3.5], "North Beach", "region_north_beach"),
            ([-963.4, 6235.0, 38.6], "North Beaches", "region_north_beaches"),
            ([-8691.6, 1085.7, 1.4], "Open Sea", "region_sea"),
            ([689.8, -546.0, 5.7], "Port Vice City", "region_port"),
            ([1740.5, -226.9, 8.9], "Ocean Beach", "region_south_beach"),
            ([-1125.1, 1318.7, 6.5], "Suburbs", "region_suburbs"),
            ([489.2, 1212.5, 3.0], "Rialto Islands", "region_venetian_islands"),
            ([466.5, -2033.4, 5.4], "Catalan Key", "region_virginia_keys"),
        ];
        for (pos, expected_name, expected_asset) in cases {
            assert_eq!(
                lookup(pos),
                Some(RegionInfo { name: expected_name, asset: expected_asset }),
                "pos {pos:?}"
            );
            assert_eq!(name(pos), Some(expected_name));
        }
        assert_eq!(lookup([20_000.0, 20_000.0, 0.0]), None);
    }

    #[test]
    fn table_boxes_are_valid_and_sorted_by_area() {
        let mut prev_area = 0.0f64;
        for r in REGIONS {
            assert!(r.x.0 < r.x.1, "{} invalid x bounds", r.name);
            assert!(r.y.0 < r.y.1, "{} invalid y bounds", r.name);
            assert!(!r.asset.is_empty() && r.asset.len() <= 32, "bad asset key {}", r.asset);
            assert!(
                r.asset.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                "non-discord-safe asset key {}",
                r.asset
            );
            let area = f64::from(r.x.1 - r.x.0) * f64::from(r.y.1 - r.y.0);
            assert!(area + 1.0 >= prev_area, "{} ({area}) out of area order after {prev_area}", r.name);
            prev_area = area;
        }
    }

    #[test]
    fn the_first_rectangle_holding_the_point_names_it() {
        let table = [
            Region { name: "Inner", asset: "inner", x: (0.0, 10.0), y: (0.0, 10.0) },
            Region { name: "Outer", asset: "outer", x: (-100.0, 100.0), y: (-100.0, 100.0) },
        ];
        assert_eq!(lookup_in(&table, [5.0, 5.0, 30.0]), Some(RegionInfo { name: "Inner", asset: "inner" }));
        assert_eq!(lookup_in(&table, [50.0, -5.0, 0.0]), Some(RegionInfo { name: "Outer", asset: "outer" }));
        assert_eq!(lookup_in(&table, [500.0, 0.0, 0.0]), None);
    }
}
