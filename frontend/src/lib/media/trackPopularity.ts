export type TrackPopularityTier = 'album_standout' | 'widely_played';

export type TrackPopularityTiers = Partial<Record<string, TrackPopularityTier>>;
