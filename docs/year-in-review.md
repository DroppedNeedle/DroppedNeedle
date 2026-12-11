# Your year in review

Your year in review is one long page of your own listening for a calendar year: what you played most, who was new to you and when you played. Open it from the card near the top of Profile, or go to `/your-year`. A ticket also appears on Home from 1 December to 15 January once you have enough plays for the year. Past years are at `/your-year/2025` and so on, and the year switch at the top moves between them.

## Contents

- [What the page shows](#what-the-page-shows)
- [What counts](#what-counts)
- [The calendar](#the-calendar)
- [Who sees it](#who-sees-it)
- [Playing your year: Needle Drop](#playing-your-year-needle-drop)
- [Saving an image](#saving-an-image)
- [Forgetting and deleting](#forgetting-and-deleting)

## What the page shows

From top to bottom:

- **The year**: the days it covers, about how many hours you listened, your plays, the artists you played and how many were new to you, and your No. 1 album on its sleeve. While the year is still running it is marked "So far", and it fills in as you play.
- **Top albums**: the next nine after your No. 1, each with its rank and plays.
- **Top artists**: your No. 1 artist, then the next nine.
- **Top songs**: your ten most played songs. Play all queues the ones your library can play, in rank order. A song whose file has gone missing says "Missing" under its artist and keeps its cover. A song your library doesn't hold, or that you excluded, says "Not in library", and can show artwork from the release in its imported ListenBrainz history. When you have one copy of a song that plays and one that doesn't, the list shows the one that plays.
- **New to you**: how many artists you first played that year, the ones you played most, and the first one you met.
- **By month**: your plays in each month, the busiest marked, with the album you had on repeat that month.
- **The receipt**: plays and hours, the year's first play, new artists, your longest run of days with music, your busiest day, how many days you played anything, and the time zone the year was counted in.

A part with too little in it is left out: a top list needs three entries, and the months need plays in at least two of them. Until a year has 30 plays and 5 artists, the page shows only its play count so far and a card saying so.

## What counts

Your plays made here: in the web player and in every music app you connect to DroppedNeedle (see [Connect your music app](connect-your-app.md)). A play counts for the album its track is on now, and a song on an album and on a best-of counts as one song.

Your ListenBrainz history tells which artists you had heard before the year, so an artist you played for years elsewhere is not "new to you". On its own it adds no play, minute or place in a list.

**Include my ListenBrainz listens**, under the date span once you have imported your ListenBrainz history (Profile > Scrobbling & Discovery), counts the year's imported listens beside your plays here: in the numbers, the lists, the genres, the past-year switcher, the story and the images, which then say so. It is off until you turn it on, it changes only your year, and your account remembers it across your devices. A listen counts as the library's song when a live track carries its recording, else when a track has the same title and artist (ListenBrainz sometimes names another recording of the same song), preferring a copy on an album you own. It counts as the library's artist when one carries its artist id (or its matched track's artist); otherwise it counts under its own names. Its minutes are its library track's length, so hours and minutes are labelled as library hours and library minutes while ListenBrainz listens count, and a listen of a song the library lacks adds a play but no minutes. A listen within 30 minutes of a matching play here is not counted twice. In your first year, with no plays here and no ListenBrainz history before it, every artist would be new, so "new to you" is left out.

An imported listen can match a MusicBrainz recording ID in a music file's tags. When the song is in your library, the recap and its exported images use the cover selected by **Prefer local cover art**.

How a playback ended (finished, skipped, stopped) never counts: a play is a play.

A genre counts a play for each genre its track's tags carry; a song with no genre tags counts for the genres DroppedNeedle has learned for its artist. Genre names ignore capitals, accents, and punctuation, so "Hip-Hop" and "hip hop" count as one genre.

The hours are the lengths of the songs you played, not the time you spent listening, so they are about right. A song whose length is unknown adds nothing, which makes the number a little low.

## The calendar

The year runs from 1 January to 31 December in your device's time zone, so a play at 11 pm on New Year's Eve counts in the year your own clock says. The receipt names the zone. A play that reaches the server late, such as from a phone app that was offline, still counts in the year it was made.

## Who sees it

Only you. Nobody else can open your year, an admin included, and nothing on the page compares you with anyone else on the server.

The Wrapped API an admin can set up for outside services is a separate thing (see [Wrapped API](accounts-and-sign-in.md#wrapped-api)).

## Playing your year: Needle Drop

**Play your year**, at the top of the page, opens your year as a story called Needle Drop: one fact to a card, full screen, ending on a summary ticket. Each card moves on by itself after a few seconds.

The cards go: your minutes (with the hours beneath), your No. 1 artist and then your top five with their minutes, the same for songs and for albums, your top genres, the artists new to you, your No. 1 artist in each month, your biggest month, your Needle Drop playlist with a button to play it, and the summary. On a listens-only year with no library minutes, the minutes card and the summary's minutes cell are left out. Your No. 1 artist prints as a halftone on dark stock, covers sit whole on sleeves, each month's avatar ring takes the colour of its artist's photo, and the coloured cards take their colours from your year: the covers of your top albums and songs are matched to the app's colours, the ones they use most coming first, so the story's colours change with your music. A year whose covers have little colour takes the colours next to its main one, and a year with no covers to read takes the app's colours in order.

- **On a phone:** tap the right side or swipe left for the next card, tap the left side or swipe right to go back, hold to pause, and swipe down to close. Previous and Next buttons sit beside Share at the bottom too.
- **On a computer:** the story is a card in the middle of the screen with buttons beside it. The arrow keys move, Space pauses and Escape closes.

With reduced motion set on your device, the cards don't move on by themselves.

Your Needle Drop playlist, the year's 100 most played songs, is kept up to date with your lists on rotation (see [Lists on rotation](playlists-on-rotation.md)).

**Share this card** draws the card shown as an image (1080 by 1920) on your device, in the card's own look, and opens the share sheet, or saves the image where the browser can't share files. The summary shares its ticket. As with Save image, the cards show no name or server address, and nothing is uploaded.

## Saving an image

Save image, at the top of the page and at its foot, draws a picture of your year on your own device in one of two shapes: Story (1080 by 1920) and Square (1080 by 1080, your top album covers with the year and your hours). The story shows the year, your No. 1 album, your top five artists and albums, your hours and how many artists were new to you. On a listens-only year with no library hours, the story stat and the square footer show your plays instead. It never shows your name, your user name or your server's address. Save downloads it as a PNG. Share opens your device's share sheet where the browser can share files, as on most phones; elsewhere there is only Save. It is always drawn in the dark look, whatever theme you use, and nothing is uploaded.

## Forgetting and deleting

Forget my history (Profile > Scrobbling & Discovery) keeps plays made here, but forgets your ListenBrainz history: artists you had heard only there may show as new, and if **Include my ListenBrainz listens** is turned on, those imported listens are removed from your year as well. Deleting your account removes your plays, and your year with them.
