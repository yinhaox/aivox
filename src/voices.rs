//! 音色表。
//!
//! ID 取自服务端 `session.update` 的校验列表，共 92 个；
//! 别名为界面展示用，会话中始终使用 ID。

/// 一个可选音色。
pub struct Voice {
    pub id: &'static str,
    pub label: &'static str,
}

impl Voice {
    /// 搜索匹配串。
    pub fn haystack(&self) -> String {
        format!("{} {}", self.id, self.label).to_lowercase()
    }
}

macro_rules! voices {
    ($( ($id:literal, $label:literal) ),* $(,)?) => {
        &[ $( Voice { id: $id, label: $label } ),* ]
    };
}

/// 全部音色。
pub const VOICES: &[Voice] = voices![
    ("longanqian", "龙安茜"),
    ("longanlingxin", "龙安灵心"),
    ("longanlufeng", "龙安陆风"),
    ("longanlingxi", "龙安灵犀"),
    ("longanxiaoxin", "龙安心心"),
    ("longanfengyue", "龙安风月"),
    ("longanyuanfei", "龙安远飞"),
    ("longanhuan_v3.6", "龙安欢"),
    ("longjielidou_v3.6", "龙杰力豆"),
    ("longpaopao_v3.6", "龙泡泡"),
    ("longhuohuo_v3.6", "龙火火"),
    ("longchuanshu_v3.6", "龙川树"),
    ("loongmary", "Mary"),
    ("loongeva_v3.6", "Eva"),
    ("loongjohn", "John"),
    ("daniel", "Daniel"),
    ("echo", "Echo"),
    ("hannah", "Hannah"),
    ("sherry", "Sherry"),
    ("longanqian_v3.1", "龙安茜 v3.1"),
    ("yuxiaoyun_v3.1", "于小云"),
    ("qiaoxiaojiao_v3.1", "乔小乔"),
    ("xiaxiaochen_v3.1", "夏晓晨"),
    ("anmingyuan_v3.1", "安明远"),
    ("wenhuaiqing_v3.1", "温怀清"),
    ("anxiaolan_v3.1", "安小蓝"),
    ("xieshurou_v3.1", "谢淑柔"),
    ("baiqinglan_v3.1", "白清岚"),
    ("xuyuyuan_v3.1", "许雨媛"),
    ("anruorou_v3.1", "安若柔"),
    ("wenhuaizhi_v3.1", "温怀之"),
    ("xiaoxingzhi_v3.1", "肖行之"),
    ("guyunshu_v3.1", "顾云舒"),
    ("huozhuoshi_v3.1", "霍卓石"),
    ("yeqinghe_v3.1", "叶清和"),
    ("yunhuanhuan_v3.1", "云欢欢"),
    ("xuxiaoqiao_v3.1", "许小乔"),
    ("baianran_v3.1", "白安然"),
    ("xuyanchu_v3.1", "徐雁初"),
    ("yezhiqing_v3.1", "叶知清"),
    ("andi_v3.1", "Andy"),
    ("anyuqing_v3.1", "安雨晴"),
    ("emily_v3.1", "Emily"),
    ("luna_v3.1", "Luna"),
    ("eric_v3.1", "Eric"),
    ("luca_v3.1", "Luca"),
    ("abby_v3.1", "Abby"),
    ("annie_v3.1", "Annie"),
    ("ava_v3.1", "Ava"),
    ("beth_v3.1", "Beth"),
    ("betty_v3.1", "Betty"),
    ("cally_v3.1", "Cally"),
    ("cindy_v3.1", "Cindy"),
    ("donna_v3.1", "Donna"),
    ("andy_v3.1", "Andy"),
    ("brian_v3.1", "Brian"),
    ("david_v3.1", "David"),
    ("longanyuanfei_v3.1", "龙安远飞 v3.1"),
    ("longjielidou_v3.1", "龙杰力豆 v3.1"),
    ("longanlingxi_v3.1", "龙安灵犀 v3.1"),
    ("longhuohuo_v3.1", "龙火火 v3.1"),
    ("longyingtao_v3.1", "龙樱桃"),
    ("longanya_v3.1", "龙安雅"),
    ("longwan_v3.1", "龙婉"),
    ("longxing_v3.1", "龙星"),
    ("longhua_v3.1", "龙华"),
    ("longhan_v3.1", "龙涵"),
    ("longanzhi_v3.1", "龙安智"),
    ("longzhe_v3.1", "龙哲"),
    ("longanyang_v3.1", "龙安阳"),
    ("libai_v3.1", "李白"),
    ("longling_v3.1", "龙灵"),
    ("longniuniu_v3.1", "龙妞妞"),
    ("longshanshan_v3.1", "龙姗姗"),
    ("longpaopao_v3.1", "龙泡泡 v3.1"),
    ("loongstella_v3.1", "Stella"),
    ("longyuan_v3.1", "龙媛"),
    ("longmiao_v3.1", "龙喵"),
    ("longsanshu_v3.1", "龙三叔"),
    ("longanli_v3.1", "龙安丽"),
    ("longanwen_v3.1", "龙安雯"),
    ("longanlang_v3.1", "龙安朗"),
    ("longxiaoxia_v3.1", "龙小小"),
    ("longanchong_v3.1", "龙安冲"),
    ("yunque01", "云雀"),
    ("lytx01", "lytx01"),
    ("guanke01", "guanke01"),
    ("xiaogai_yhty", "小概"),
    ("longanlingxin_v3.1", "龙安灵心 v3.1"),
    ("xunanchuan_v3.1", "许南川"),
    ("longanhuan_v3.1", "龙安欢 v3.1"),
    ("longanfengyue_v3.1", "龙安风月 v3.1"),
];

/// 按 ID 取别名，未知 ID 原样返回。
pub fn label_of(id: &str) -> &str {
    VOICES
        .iter()
        .find(|voice| voice.id == id)
        .map_or(id, |voice| voice.label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique() {
        let mut ids: Vec<&str> = VOICES.iter().map(|voice| voice.id).collect();
        ids.sort_unstable();
        let total = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), total);
    }

    #[test]
    fn unknown_id_falls_back_to_itself() {
        assert_eq!(label_of("unknown"), "unknown");
        assert_eq!(label_of("longanqian"), "龙安茜");
    }
}
