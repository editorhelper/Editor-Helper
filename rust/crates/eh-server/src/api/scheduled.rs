//! Запланированная публикация: раз в полминуты сервер сам публикует карточки, у которых
//! наступило время. Проверки те же, что у кнопки «Опубликовать»; при ошибке карточка
//! остаётся запланированной с причиной в ScheduleError и пробуется снова.

use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::app::Shared;
use crate::time::NetDate;

pub async fn publish_due(state: &Shared, now: DateTime<Utc>) -> anyhow::Result<usize> {
    let catalog = state.catalog.load_catalog().await?;
    let due: Vec<String> =
        catalog.resources.iter().filter(|r| r.status == "scheduled" && r.scheduled_at.is_some_and(|at| at <= now)).map(|r| r.id.clone()).collect();
    let mut published = 0;
    for id in due {
        // Карточку могли поменять, пока мы шли по списку: перечитываем
        let Some(mut record) = state.catalog.find(&id).await? else { continue };
        let Some(at) = record.scheduled_at.filter(|at| record.status == "scheduled" && *at <= now) else { continue };
        match crate::api::admin::try_publish(&mut record, state).await {
            None => {
                record.published_at = NetDate(at);
                record.scheduled_at = None;
                record.schedule_error = None;
                published += 1;
                tracing::info!("Scheduled card {} published", record.id);
            }
            Some(error) => {
                if record.schedule_error.as_deref() == Some(error.as_str()) {
                    continue; // та же ошибка: не переписываем файл каждые 30 с
                }
                tracing::warn!("Scheduled card {} could not be published: {error}", record.id);
                record.schedule_error = Some(error);
            }
        }
        state.catalog.upsert(record).await?;
    }
    Ok(published)
}

pub fn spawn(state: Shared, interval: Duration) {
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(interval);
        loop {
            timer.tick().await;
            if let Err(e) = publish_due(&state, Utc::now()).await {
                tracing::warn!("Scheduled publishing failed, will retry: {e}");
            }
        }
    });
}
