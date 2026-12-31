# Lists on rotation

Lists on rotation are five playlists DroppedNeedle makes for you from your own library and keeps fresh, plus your year's Needle Drop beside them. Two of the five are always there, Added recently and On repeat. The other three take turns: every Monday they are swapped for other ideas, and the shuffled ones get new songs. They sit at the top of Playlists, under "Made for you", after Your Weekly Mix.

## Contents

- [The ideas](#the-ideas)
- [When they change](#when-they-change)
- [Keeping one, saving a copy](#keeping-one-saving-a-copy)
- [In music apps](#in-music-apps)
- [Turning them off](#turning-them-off)
- [Smart playlists](#smart-playlists)

## The ideas

Each list is made from one idea. Only your own rows count: your plays here (in the web player and in your music apps), your ratings and hearts, the songs you marked played, and the artists you follow. Nothing is asked of an outside service.

| List | Songs |
|---|---|
| Added recently | The newest 50 songs in the library. Always on. |
| On repeat | Songs you played twice or more in the last 30 days, most played first, up to 40. Always on. |
| Forgotten favourites | Songs rated 4 stars or more, or hearted (the song or its album), that you have not played in 6 months. |
| Deep cuts | Songs you never played from the 20 albums you play most. |
| Five stars | Songs you rated 5 stars. |
| Never played | Songs you have never played or marked played. |
| Artists you follow | Songs by artists you follow that you have not played in the last 30 days. |
| Lossless | FLAC, WAV and ALAC files. |
| A year ago | What you played in the 30 days up to this day a year ago, most played first. |
| The 1990s (a decade) | Songs from one decade. Each time it comes on, it moves to the next decade with enough songs. |
| Long ones | Songs of 7 minutes or more. |
| Needle Drop 2026 | Your 100 most played songs this year (from 1 January, UTC), most played first. Always on, beside the five. |

Forgotten favourites and Five stars take one copy of a song you have on several albums, when its recording is verified ([Other copies of a song](library.md#other-copies-of-a-song)). A list needs 20 songs to go on (the always-on lists need 10). On the Playlists page, the dashed Ideas tile after the lists names the ideas waiting their turn, with those skipped because they have too few songs under it.

Never played, Lossless, Long ones and the decade list draw from the whole library you see, which on a shared server is often everyone's music. So they start with songs by your artists: the ones Discover counts as yours, and the artists close to them. Songs by other artists fill the rest of the 50. Turn off **Lists follow my taste** under Profile > Home and Discover to draw from the whole library alike.

## When they change

Every Monday at 00:00 UTC the three rotating lists are picked again: ideas that were not on lately come first, and ideas with too few songs are skipped. Lists that draw their songs at random (all but Added recently, On repeat, A year ago and Needle Drop) draw a new 50 at the same time. Five stars, Lossless, Long ones and the decade keep those 50 all week; Never played, Deep cuts, Forgotten favourites and Artists you follow also drop a song once you play it. The others follow your library and your plays. Every list is brought up to date once a day.

The lists are made for people who used DroppedNeedle in the last two weeks.

On the first refresh of a new year, last year's Needle Drop becomes an ordinary playlist of yours, which you can keep, change or delete, and the new year's starts once you have played 10 songs.

## Keeping one, saving a copy

Open a list to see how it is made.

- **Keep on rotation** keeps a rotating list as one of your five after Monday. Its songs still change.
- **Save a copy** makes an ordinary playlist of yours with the same songs, named with today's date, and opens it. You can change that one as you like.

A list on rotation can't be renamed, shared or edited, since the app rewrites it. You can delete one; it stays away until the next Monday.

## In music apps

The lists show in your Subsonic and Jellyfin apps like your other playlists, marked read-only where the app shows that. When a list rotates out, it leaves the app at the app's next sync.

## Turning them off

Turn off **Lists on rotation** under Profile > Home and Discover. That deletes the lists. Turning it back on makes a fresh set within a minute or so. Turning **Lists follow my taste** on or off redraws the lists' songs within a minute or so.

## Smart playlists

A smart playlist is a set of rules you save yourself: up to 16 rules, matching all of them or any of them, across your rating, favourite, artist, album artist, genre, sound tag (`is` or `is not`, over the 14 curated tags when [sound analysis](library.md#sound-analysis) is on), track year, date added, duration, lossless, play count, and last played. **Artist in my taste** (`is` or `is not`) matches songs by the artists Discover counts as yours and the close artists of theirs your library holds, less any you marked "Not this artist"; it is read for whoever views the list, so a shared smart playlist follows each listener's own taste, and matches nothing until Discover knows your artists. Rules can also form one nested level of all/any groups. Its songs are evaluated live against your library and personal listening history. Pick a sort order (`title`, `date added`, `artist`, `album`, `random`, `play count`, `rating`, or `last played`) and, if you like, a track limit up to 10,000. You can keep up to 100 smart playlists. Under **Playlists**, choose **New smart playlist** in the Smart playlists heading and name it, filter **Tracks** with **Rules** and choose **Save as smart playlist**, or choose **Import** > **Navidrome smart playlist** to read a `.nsp` file into an editor draft with a kept/skipped report before saving.

Open one to play or shuffle every song it matches. **Edit rules** changes its name and rules, sort order, and limit, and its menu deletes it. Deleting it keeps your songs and ratings.

Smart playlists are private to your account and live in the web app and apps that use DroppedNeedle's own API. They also show in Subsonic and Jellyfin apps as read-only playlists while **Smart playlists** is on under Profile > Apps and sharing (on by default); a smart playlist with no limit shows its first 10,000 songs there. See [Tracks smart filters](library.md) and [Saved smart playlists](connect-your-app.md#saved-smart-playlists) for the rules and API details.
