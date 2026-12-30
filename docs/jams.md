# Jams

A Jam is a queue you share with the people you invite. Your player plays it. Everyone else sees what plays and what is next, adds songs of their own, and can play it along on their own device.

## Contents

- [Starting one](#starting-one)
- [Hosting](#hosting)
- [Which device plays](#which-device-plays)
  - [Playing from a music app](#playing-from-a-music-app)
- [Joining one](#joining-one)
- [Adding songs](#adding-songs)
- [Listen along](#listen-along)
- [Let others skip and move songs](#let-others-skip-and-move-songs)
- [Guests](#guests)
- [Your own queue](#your-own-queue)
- [How it ends](#how-it-ends)
- [Limits](#limits)

## Starting one

Play a song from your library, open the queue and press **Jam**. Pick people now or invite them later. Only people with a display name saved under Profile can be found.

The songs go in from the one playing on, in the order they would have played, and the music goes on without a break. Songs from YouTube or a media server stay out, and so do those Skip by rating would pass over.

## Hosting

The queue button and the Jam button in the top bar open the same list. You can pick a song, drag songs, take them out and clear what is next. If others added some of those, it asks first.

- **Songs people add wait for your OK.** Let one in, let all in, or turn one down. "Approve songs first" in the Jam's settings turns that off. Songs already waiting go on waiting.
- **What others ask for plays before the rest of your own songs,** in the order it was asked for. If you pick a song further down, the requests you passed play right after it.
- **Add to Queue** puts your songs at the end, **Play Next** right after the one playing. **Play** on a song or an album puts it next and starts it.
- Shuffle, Repeat, Skip by rating, and Queue DJ are paused during a Jam so no one's song is passed over or auto-filled over the shared queue. On the Listening Room turntable and player bar, the Queue DJ control explains that it is unavailable while a Jam is active and resumes automatically once the Jam ends.

## Which device plays

One of your tabs or devices plays the Jam. The others show it. Press **Play here**, or Play in the player bar, to move it.

Closing the player pauses the Jam, and so does signing out, or reloading or closing the tab that plays it. Press Play to go on. If that device loses the server, it goes on with the song it has loaded, and everyone sees "Waiting for" you once that song is over.

### Playing from a music app

You can also play your Jam from a Subsonic app. Pause it in DroppedNeedle, open the Jam's playlist in the app and press Play: the Jam follows each song, pause and jump. **Play here**, or Play in the player, brings it back. Stop the app too, as DroppedNeedle can't.

It works with apps that say when they pause: Symfonium 15 or newer, Feishin, Supersonic and Tempus, with scrobbling switched on. Other Subsonic apps play the songs, but the Jam doesn't follow.

- **The app has its own copy of the list.** It doesn't hear of songs added, moved or taken out until you open the playlist again. Some apps keep the old list until you pull down to refresh. Opening it again starts the song from the beginning, for everyone. Songs people asked for that the app passes over play right after.
- **Pause in the app, don't stop.** After a stop the Jam runs on to the end of that song.
- **Your own listening can show.** Once you have opened the Jam in an app, songs you play there that are in the Jam count as the Jam, also from an album. Anything else pauses the Jam, and the app no longer plays it until you open the Jam's playlist again. Symfonium opens every playlist by itself.
- **After the Jam** the app's own queue may be the one that comes back, with Undo.

## Joining one

An invite shows as a message with **Join**, and as a number on the Jam button in the top bar until you answer it, the host takes it back or the Jam ends. **Not now** turns it down, and the host can ask again.

You can be in one Jam at a time. Joining another means leaving yours first.

## Adding songs

While you are in somebody's Jam, the menu of any song or album in the library has **Add to Jam**. It is not in the menus of YouTube, Jellyfin, Navidrome or Plex music: only songs in the library can go in, so everyone can hear them.

Your songs may wait for the host's OK first. Those are at the top of the Jam, and you can take them back there. A name on a song says who asked for it. You can also take out a song of yours that has not started yet.

In a Subsonic app, the Jam is one of your playlists: add songs to it there. See [What apps get](connect-your-app.md#what-apps-get).

## Listen along

While you are in somebody's Jam, the **Listen along** switch at the top of it plays the Jam on your own device, in time with the host. The host picks the songs, skips, seeks and pauses, and the songs go into each other with the host's crossfade. Volume and sound stay yours.

- **Your own queue comes back,** paused where it was, when you turn the switch off, close the player, reload, leave, or the Jam ends. Starting a radio station, a Daily Mix, a video, or a song not in your library turns Listen along off too. Turn Listen along off or close the player to play your own library music.
- **Pause is yours.** The Jam goes on without you, and Play joins back in where it is by then.
- **Playing or adding from your library** puts those songs in the Jam while you listen along, with the same queue and approval rules as **Add to Queue**.
- **How close it is:** about a quarter of a second from the host's device, and up to 2 seconds on a song the server converts for your browser. On a slow connection it takes a few seconds to get there when it starts. Bluetooth adds its own delay, and two devices in one room echo.
- **If the host's device goes quiet,** you hear the song playing and one more. Then it waits for the host. A song that won't play on your device is silent, and the next one tries again.
- What you hear counts in your own history, like anything else you play.

Each listener streams the songs for themselves. A song that has to be converted is converted for each of them, and the server converts as many at once as it has CPUs.

## Let others skip and move songs

By default only you control playback and the order of the songs. Turn on **Others can skip and move songs** in the Jam's settings, and everyone with an account in the Jam can too. Your own other tabs and devices always can.

- **What others can do:** go to the previous or next song, seek in the song that plays, and drag the songs to come into another order.
- **What stays yours:** letting songs in, taking out other people's songs, **Clear**, **Play Next**, picking a song from the list, and pause and play.
- **Your device does the skipping.** A press goes to the device you're playing on, and the Jam follows it. If it doesn't answer within 5 seconds, the person who pressed is told so. While you're paused, the controls are locked.
- **Not while you play from an app:** DroppedNeedle can't control a Subsonic app, so the skip and seek controls are locked.
- **Not for guests:** they can only suggest songs and take back their own.
- **Seeking in a converted song** starts a new conversion for everyone listening along, so they hear a short silence each time.

## Guests

If share links are on under Settings > Sign-in and access and you are an admin or a trusted user who may download, you can make a guest link for your Jam. Anyone with the link and its 6-digit code joins without an account.

- **What guests see:** what plays now, what is next, their own songs, and a search over every title and artist in the library. Guests never hear audio, see covers, or see other people's names. Guest searches stay in your library and call no outside service.
- **Changing the code:** **New code**, or taking a joined guest out, picks a new 6-digit code and clears anyone waiting at the door. Guests who are already in stay in.
- **After 100 wrong codes:** a right code waits at the door until you let that person in. **New code** starts the count again and clears the door.
- **Limits:** up to 50 guests at once, 5 songs still to come or waiting each, and 100 across all guests. Their songs wait for your OK like anyone else's, and a guest joining or adding a song does not put off the 8-hour idle timer.
- **Turn off:** clears the code and removes every guest along with their waiting songs. Songs already let in stay. You can still turn it off if you later lose the right to share.

## Your own queue

- **In somebody's Jam,** nothing happens to it. Your player and your queue stay as they are, on this device and in your apps. While you listen along they wait, and nothing is saved over them.
- **In your own,** the queue you had waits, and nothing is saved over it while the Jam is on. If you end the Jam while one of your devices plays it, the Jam's songs become your queue there and play on, and the queue from before is gone, with any songs that could not go in. If no tab of yours was playing it, the queue from before is back and the Jam's list is gone.

## How it ends

The host can end a Jam or take someone out of it, and anyone else can leave whenever they like. A Jam nobody changes for 8 hours ends by itself. A guest's open page says so. Songs you added stay in when you leave; those still waiting go.

## Limits

- 500 songs, counting the one playing, those after it and those waiting.
- 20 people, with the host and those invited but not in yet.
- 50 guests without an account, plus up to 10 waiting at the door after 100 wrong codes.
- 5 songs still to come or waiting per guest, and 100 across all guests together.
