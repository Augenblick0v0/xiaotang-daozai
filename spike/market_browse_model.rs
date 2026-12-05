//! 集市的用途分类、查询和分页。

use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Category {
    Daily,
    Information,
    Quota,
    Appearance,
    Devices,
}

impl Category {
    pub(super) const ALL: [Self; 5] = [
        Self::Daily,
        Self::Information,
        Self::Quota,
        Self::Appearance,
        Self::Devices,
    ];

    fn labels(self) -> (&'static str, &'static str) {
        match self {
            Self::Daily => ("日常工具", "Daily tools"),
            Self::Information => ("行情资讯", "Market news"),
            Self::Quota => ("AI 额度", "AI Quota"),
            Self::Appearance => ("外观与交互", "Appearance"),
            Self::Devices => ("设备适配", "Device support"),
        }
    }

    pub(super) fn label(self) -> &'static str {
        let (chinese, english) = self.labels();
        if crate::locale::is_english() { english } else { chinese }
    }
}

pub(super) fn category(id: &str, owner: Option<&str>) -> Category {
    match owner {
        Some("appearance" | "pages") => Category::Appearance,
        Some("quota") => Category::Quota,
        Some("wireless") => Category::Devices,
        // 独立功能的归属只决定设置入口，已有专用插件按用途归类。
        Some("status") | None => match id {
            "bee.btc"
            | "daozai.gold"
            | "hawkings.footballscoreboard"
            | "shuiruzhu.hotboard"
            | "sunwenjun131483.stock-tracker"
            | "w2cl.stock" => Category::Information,
            "wwrog.rog-battery" => Category::Devices,
            _ => Category::Daily,
        },
        _ => Category::Daily,
    }
}

pub(super) fn matches_query(
    query: &str,
    name: &str,
    author: &str,
    description: &str,
    category: Category,
) -> bool {
    let query = query.trim();
    if query.is_empty() {
        return true;
    }
    let (chinese, english) = category.labels();
    let fields = [name, author, description, chinese, english].map(str::to_lowercase);
    query
        .to_lowercase()
        .split_whitespace()
        .all(|term| fields.iter().any(|field| field.contains(term)))
}

const PAGE_SIZE: usize = 6;

pub(super) fn page_count(total: usize) -> usize {
    total.div_ceil(PAGE_SIZE).max(1)
}

pub(super) fn page_range(total: usize, page: usize) -> Range<usize> {
    let start = (page.clamp(1, page_count(total)) - 1) * PAGE_SIZE;
    start..start.saturating_add(PAGE_SIZE).min(total)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PageItem {
    Number(usize),
    Ellipsis,
}

pub(super) fn page_items(page: usize, pages: usize) -> Vec<PageItem> {
    if pages <= 7 {
        return (1..=pages).map(PageItem::Number).collect();
    }
    let page = page.clamp(1, pages);
    let visible = [
        1,
        page.saturating_sub(1).max(1),
        page,
        page.saturating_add(1).min(pages),
        pages,
    ];
    let mut items = Vec::new();
    let mut previous = 0;
    for number in visible {
        if number == previous {
            continue;
        }
        if number - previous > 1 {
            items.push(PageItem::Ellipsis);
        }
        items.push(PageItem::Number(number));
        previous = number;
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn market_categories_match_all_nineteen_catalog_entries() {
        use Category::*;
        let entries = [
            ("bee.btc", "status", Information),
            ("cayww.liquid-glass", "appearance", Appearance),
            ("daozai.days", "status", Daily),
            ("daozai.gold", "status", Information),
            ("daozai.live-pay", "status", Daily),
            ("daozai.notes", "status", Daily),
            ("daozai.page-shortcuts", "pages", Appearance),
            ("daozai.wireless-receivers", "wireless", Devices),
            ("daozai.world-clock", "status", Daily),
            ("hawkings.footballscoreboard", "status", Information),
            ("luongthimydieu.magpie-quota", "quota", Quota),
            ("mixicecream.prism-wave", "appearance", Appearance),
            ("shuiruzhu.hotboard", "status", Information),
            ("sunwenjun131483.stock-tracker", "status", Information),
            ("swidan123.word-cards", "status", Daily),
            ("w2cl.stock", "status", Information),
            ("workbuddy.merit-fish", "status", Daily),
            ("wwrog.rog-battery", "status", Devices),
            ("xiaogua.ai", "quota", Quota),
        ];
        for (id, owner, expected) in entries {
            assert_eq!(category(id, Some(owner)), expected, "{id}");
        }
        assert_eq!(
            Category::ALL.map(Category::label),
            ["日常工具", "行情资讯", "AI 额度", "外观与交互", "设备适配"],
        );
    }

    #[test]
    fn market_categories_use_owner_for_new_plugins_and_keep_old_entries_visible() {
        use Category::*;
        for (owner, expected) in [
            ("calendar", Daily),
            ("tasks", Daily),
            ("mail", Daily),
            ("status", Daily),
            ("quota", Quota),
            ("appearance", Appearance),
            ("pages", Appearance),
            ("wireless", Devices),
            ("future-owner", Daily),
        ] {
            assert_eq!(category("example.new-plugin", Some(owner)), expected);
        }
        assert_eq!(category("example.stock", Some("status")), Daily);
        assert_eq!(category("bee.btc", None), Information);
        assert_eq!(category("example.legacy", None), Daily);
    }

    #[test]
    fn market_query_matches_all_terms_across_fields_with_unicode_case() {
        let matches = |query| {
            matches_query(
                query,
                "行情终端",
                "Élodie",
                "支持 USDT 报价",
                Category::Information,
            )
        };
        assert!(matches("  \t "));
        assert!(matches("终端"));
        assert!(matches("ÉLODIE\tusdt"));
        assert!(matches("行情资讯  报价"));
        assert!(!matches("ÉLODIE 拍照"));

        assert!(matches_query("кот", "Кот", "", "", Category::Daily));
        assert!(matches_query("ai 额度", "", "", "", Category::Quota));
    }

    #[test]
    fn market_pages_use_six_items_and_clamp_out_of_range_requests() {
        assert_eq!(page_count(0), 1);
        assert_eq!(page_count(6), 1);
        assert_eq!(page_count(7), 2);
        assert_eq!(page_count(19), 4);
        assert_eq!(page_range(0, 99), 0..0);
        assert_eq!(page_range(19, 0), 0..6);
        assert_eq!(page_range(19, 2), 6..12);
        assert_eq!(page_range(19, 3), 12..18);
        assert_eq!(page_range(19, 4), 18..19);
        assert_eq!(page_range(19, usize::MAX), 18..19);
        assert_eq!(page_range(usize::MAX, usize::MAX).end, usize::MAX);
    }

    #[test]
    fn market_page_buttons_keep_endpoints_and_neighbors_without_duplicates() {
        use PageItem::{Ellipsis, Number};
        assert_eq!(
            page_items(2, 4),
            vec![Number(1), Number(2), Number(3), Number(4)],
        );
        assert_eq!(
            page_items(5, 12),
            vec![
                Number(1),
                Ellipsis,
                Number(4),
                Number(5),
                Number(6),
                Ellipsis,
                Number(12)
            ],
        );
        assert_eq!(
            page_items(1, 12),
            vec![Number(1), Number(2), Ellipsis, Number(12)]
        );
        assert_eq!(
            page_items(12, 12),
            vec![Number(1), Ellipsis, Number(11), Number(12)]
        );
        assert_eq!(
            page_items(usize::MAX, usize::MAX),
            vec![
                Number(1),
                Ellipsis,
                Number(usize::MAX - 1),
                Number(usize::MAX)
            ],
        );
    }
}
