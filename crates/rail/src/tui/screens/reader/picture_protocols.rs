//! Frame layout records the visible picture sizes. Encoding runs on the blocking pool.
//! A completion belongs to one request even when the reader closes or changes its picker.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Weak};

use ratatui::layout::Size;
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::sliced::SlicedProtocol;
use ratatui_image::{FilterType, Resize};
use tokio::sync::{Semaphore, SemaphorePermit};

use super::Reader;
use super::pictures::{DecodedPicture, MAX_PICTURES_IN_FLIGHT, Picture, Source};

// Old blocking work can finish after its reader closes. All reader sessions share these slots.
static ENCODERS: Semaphore = Semaphore::const_new(MAX_PICTURES_IN_FLIGHT);

#[derive(Clone, Eq, Hash, PartialEq)]
struct Placement {
    message: i64,
    source: Source,
    size: Size,
}

#[derive(Default)]
pub(super) struct Protocols {
    visible: RefCell<Vec<Placement>>,
    pending: HashMap<Placement, Arc<()>>,
    ready: HashMap<Placement, SlicedProtocol>,
}

pub(crate) struct PictureEncoding {
    permit: SemaphorePermit<'static>,
    placement: Placement,
    token: Weak<()>,
    picker: Picker,
    decoded: Weak<DecodedPicture>,
}

pub(crate) struct EncodedPicture {
    placement: Placement,
    token: Weak<()>,
    protocol: Option<SlicedProtocol>,
}

impl PictureEncoding {
    pub(crate) async fn encode(self) -> EncodedPicture {
        let size = self.placement.size;
        let owner = self.token.clone();
        let protocol = tokio::task::spawn_blocking(move || {
            let _permit = self.permit;
            let _owner = owner.upgrade()?;
            let decoded = self.decoded.upgrade()?;
            let encode = |picker: &Picker| {
                SlicedProtocol::new_with_resize(
                    picker,
                    decoded.image.clone(),
                    size,
                    Resize::Scale(Some(FilterType::Triangle)),
                )
            };
            match encode(&self.picker) {
                Ok(protocol) => Some(protocol),
                Err(_) if self.picker.protocol_type() != ProtocolType::Halfblocks => {
                    encode(&Picker::halfblocks()).ok()
                }
                Err(_) => None,
            }
        })
        .await
        .ok()
        .flatten();
        EncodedPicture {
            placement: self.placement,
            token: self.token,
            protocol,
        }
    }
}

impl Reader {
    pub(super) fn begin_picture_frame(&self) {
        self.protocols.visible.borrow_mut().clear();
    }

    /// Look up a terminal encoding without copying pixels or doing any scaling.
    pub(super) fn protocol(
        &self,
        message: usize,
        picture: usize,
        cols: u16,
        rows: u16,
    ) -> Option<&SlicedProtocol> {
        let id = self.detail.messages.get(message)?.id;
        let inline = self.rich_bodies.get(&id)?.pictures.get(picture)?;
        let placement = Placement {
            message: id,
            source: inline.source.clone(),
            size: Size::new(cols, rows),
        };
        let mut visible = self.protocols.visible.borrow_mut();
        if !visible.contains(&placement) {
            visible.push(placement.clone());
        }
        self.protocols.ready.get(&placement)
    }

    pub(crate) fn picture_encodings(&mut self) -> Vec<PictureEncoding> {
        self.picture_encodings_in(&ENCODERS)
    }

    pub(super) fn picture_encodings_in(
        &mut self,
        slots: &'static Semaphore,
    ) -> Vec<PictureEncoding> {
        let Some(picker) = self.picker.as_ref().filter(|_| self.rich) else {
            return Vec::new();
        };
        let cache = &mut self.protocols;
        let visible = cache.visible.get_mut();
        cache.ready.retain(|key, _| visible.contains(key));
        let mut work = Vec::new();
        for placement in visible.iter() {
            if cache.pending.len() >= MAX_PICTURES_IN_FLIGHT {
                break;
            }
            if cache.ready.contains_key(placement) || cache.pending.contains_key(placement) {
                continue;
            }
            let key = (placement.message, placement.source.clone());
            let Some(Picture::Ready(decoded)) = self.pictures.get(&key) else {
                continue;
            };
            // Reconsider the latest visible sizes on the next event instead of queueing
            // a waiter for a reader or terminal size that may no longer exist.
            let Ok(permit) = slots.try_acquire() else {
                break;
            };
            let token = Arc::new(());
            work.push(PictureEncoding {
                permit,
                placement: placement.clone(),
                token: Arc::downgrade(&token),
                picker: picker.clone(),
                decoded: Arc::downgrade(decoded),
            });
            cache.pending.insert(placement.clone(), token);
        }
        work
    }

    pub(crate) fn picture_encoded(&mut self, answer: EncodedPicture) {
        let cache = &mut self.protocols;
        if cache
            .pending
            .get(&answer.placement)
            .is_some_and(|p| Weak::ptr_eq(&Arc::downgrade(p), &answer.token))
        {
            cache.pending.remove(&answer.placement);
            if cache.visible.get_mut().contains(&answer.placement) {
                if let Some(protocol) = answer.protocol {
                    cache.ready.insert(answer.placement, protocol);
                } else {
                    let key = (answer.placement.message, answer.placement.source.clone());
                    self.pictures.insert(key, Picture::Failed);
                    self.changed();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn busy_encoders_queue_no_waiters_across_resizes_or_reader_sessions() {
        static SLOTS: Semaphore = Semaphore::const_new(1);
        let reader = || {
            let mut reader = super::super::pictures_tests::reader_with_pictures(1);
            reader.picture_read(
                4,
                Source::Inline("p0@x".into()),
                Some(DecodedPicture {
                    image: image::DynamicImage::new_rgba8(32, 32),
                    natural: (32, 32),
                }),
            );
            reader
        };
        let mut first = reader();
        assert!(first.protocol(3, 0, 12, 3).is_none());
        let outstanding = first.picture_encodings_in(&SLOTS).pop().unwrap();
        let pixels = outstanding.decoded.clone();
        drop(first);
        assert!(pixels.upgrade().is_none());
        let mut next = reader();
        for width in 12..=100 {
            next.begin_picture_frame();
            assert!(next.protocol(3, 0, width, 3).is_none());
            assert!(next.picture_encodings_in(&SLOTS).is_empty());
            assert!(next.protocols.pending.is_empty());
        }
        assert!(outstanding.encode().await.protocol.is_none());
        let latest = next.picture_encodings_in(&SLOTS).pop().unwrap();
        assert_eq!(latest.placement.size, Size::new(100, 3));
        assert!(latest.encode().await.protocol.is_some());
    }
}
