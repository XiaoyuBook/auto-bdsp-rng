use super::label_index;
use crate::GatewayError;
use bdsp_rng::{
    iv_calc::{self, StatObservation},
    species::{CHARACTERISTICS, NATURES},
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct IvRequest {
    species: u16,
    level: Option<u8>,
    nature: Option<String>,
    stats: Option<[u16; 6]>,
    evs: Option<[u8; 6]>,
    observations: Option<Vec<StatObservation>>,
    characteristic: Option<Label>,
    hidden_power: Option<Label>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Label {
    Index(u8),
    Text(String),
}

impl Label {
    fn index(self, labels: &[&str]) -> Result<u8, GatewayError> {
        match self {
            Self::Index(index) if (index as usize) < labels.len() => Ok(index),
            Self::Index(_) => Err(GatewayError::new("选项索引超出范围")),
            Self::Text(text) => label_index(&text, labels),
        }
    }
}

pub(super) fn calculate_ivs(request: IvRequest) -> Result<Value, GatewayError> {
    const HIDDEN_POWER: [&str; 16] = [
        "格斗",
        "飞行",
        "毒",
        "地面",
        "岩石",
        "虫",
        "幽灵",
        "钢",
        "火",
        "水",
        "草",
        "电",
        "超能力",
        "冰",
        "龙",
        "恶",
    ];
    let observations = if let Some(observations) = request.observations {
        observations
    } else {
        vec![StatObservation {
            level: request
                .level
                .ok_or_else(|| GatewayError::new("缺少观测等级"))?,
            stats: request
                .stats
                .ok_or_else(|| GatewayError::new("缺少观测能力"))?,
            evs: request.evs.unwrap_or_default(),
        }]
    };
    let nature = request
        .nature
        .as_deref()
        .map(|name| label_index(name, &NATURES))
        .transpose()?;
    let characteristic = request
        .characteristic
        .map(|label| label.index(&CHARACTERISTICS))
        .transpose()?;
    let hidden_power = request
        .hidden_power
        .map(|label| label.index(&HIDDEN_POWER))
        .transpose()?;
    let results = iv_calc::calculate_ivs(
        request.species,
        0,
        &observations,
        nature,
        characteristic,
        hidden_power,
    )
    .ok_or_else(|| GatewayError::new("个体值计算参数无效"))?;
    Ok(json!(
        results
            .into_iter()
            .map(
                |result| json!({"nature": NATURES[result.nature as usize], "ranges": result.ranges,
        "values": result.values, "nextLevels": result.next_levels})
            )
            .collect::<Vec<_>>()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode;

    #[test]
    fn iv_projection_returns_public_stat_order_and_nature_label() {
        let stats =
            iv_calc::calculate_stats(25, 0, 100, 0, [31, 30, 29, 28, 27, 26], [0; 6]).unwrap();
        let input =
            json!({"species":25,"nature":NATURES[0],"observations":[{"level":100,"stats":stats}]});
        let result = calculate_ivs(decode(input).unwrap()).unwrap();
        assert_eq!(result[0]["nature"], NATURES[0]);
        assert_eq!(
            result[0]["ranges"],
            json!([[31, 31], [30, 30], [29, 29], [28, 28], [27, 27], [26, 26]])
        );
    }
}
