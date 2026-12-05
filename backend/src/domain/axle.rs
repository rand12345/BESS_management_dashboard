use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AxleDirection {
    Import,
    Export,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AxleEventState {
    Upcoming,
    Active,
    Ended,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AxleEvent {
    pub start_ms: i64,
    pub end_ms: i64,
    pub direction: AxleDirection,
    pub opted_out: bool,
    pub updated_at_ms: Option<i64>,
}

impl AxleEvent {
    pub fn state_at(&self, now_ms: i64) -> AxleEventState {
        if now_ms < self.start_ms {
            AxleEventState::Upcoming
        } else if now_ms < self.end_ms {
            AxleEventState::Active
        } else {
            AxleEventState::Ended
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_state_boundaries_are_start_inclusive_and_end_exclusive() {
        let event = AxleEvent {
            start_ms: 100,
            end_ms: 200,
            direction: AxleDirection::Export,
            opted_out: false,
            updated_at_ms: None,
        };

        assert_eq!(event.state_at(99), AxleEventState::Upcoming);
        assert_eq!(event.state_at(100), AxleEventState::Active);
        assert_eq!(event.state_at(199), AxleEventState::Active);
        assert_eq!(event.state_at(200), AxleEventState::Ended);
    }

    #[test]
    fn axle_enums_serialize_as_lowercase_snake_case() {
        assert_eq!(
            serde_json::to_string(&AxleDirection::Export).unwrap(),
            "\"export\""
        );
        assert_eq!(
            serde_json::to_string(&AxleEventState::Upcoming).unwrap(),
            "\"upcoming\""
        );
    }
}
