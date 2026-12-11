import { ImagePlus } from 'lucide-react'
import { useState, useSyncExternalStore } from 'react'
import { getPhotoState, subscribePhoto, type PhotoState } from '../lib/photo'

// The "Custom" background (style id `photo`) (Account > Appearance > Background): the user's own image, read from
// this device's IndexedDB (lib/photo.ts; it is never uploaded), dimmed towards the theme background
// and blurred by the chosen intensity, with a very slow Ken Burns pan / zoom when animated
// (`.photo-layer` in index.css). Without a photo here the synced background shows. `mini` draws it
// inside a style tile, or a neutral "add photo" tile when there is none.

/** This device's photo for the signed-in user, re-rendering when it changes. */
export function usePhoto(): PhotoState {
  return useSyncExternalStore(subscribePhoto, getPhotoState)
}

export function PhotoLayer({ mini = false }: { mini?: boolean }) {
  const { url } = usePhoto()
  // The image fades in once decoded, so a reload never flashes a half-drawn photo.
  const [loaded, setLoaded] = useState<string | null>(null)
  if (!url) {
    return mini ? (
      <span className="photo-layer photo-layer-mini photo-layer-empty" aria-hidden>
        <ImagePlus size={18} strokeWidth={1.75} />
      </span>
    ) : null
  }
  return (
    <div className={mini ? 'photo-layer photo-layer-mini' : 'photo-layer'} aria-hidden>
      <img
        src={url}
        alt=""
        decoding="async"
        draggable={false}
        className={loaded === url ? 'ready' : undefined}
        onLoad={() => setLoaded(url)}
      />
    </div>
  )
}
